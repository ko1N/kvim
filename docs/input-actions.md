# Input And Actions

## Ownership

`kvim-keymap` owns terminal-neutral key values, generic bindings, the registry,
one bounded sequence resolver, dispatch ownership, and which-key hints.
`kvim-input` owns kvim commands, modes, prompts, counts, semantic pending state,
and the standalone binding preset. `kvim-terminal` converts crossterm events into
terminal-neutral keys. The editor, workspace, and TUI consume resolved commands.

State and view code must never compare crossterm events. Such an event exists
only inside `kvim-terminal`. Every other input boundary uses terminal-neutral
key and pointer values owned by `kvim-keymap`.

## Pointer Input

`kvim-keymap` owns `PointerEvent` and its terminal-neutral pointer vocabulary.
`kvim-terminal` converts crossterm mouse events into that value. The value
holds a terminal cell position, non-Shift modifiers, and a typed press, release,
drag, motion, or wheel action. Terminal cells remain distinct from source-text
coordinates. Crossterm values never cross this boundary.

A Shift-modified pointer event is ignored before it reaches editor state. The
terminal emulator then owns its native Shift-click and Shift-drag selection.

The standalone terminal session enables mouse capture. The capture lifecycle
restores terminal state on normal exit, setup failure, panic, termination,
suspend, and resume.

Hit testing uses published layout and overlay placements. It resolves an
interactive overlay first, then a sidebar or editor window, then shell chrome.
Decorative overlays pass through. Chrome with no action ignores the pointer.

A wheel acts on the region under the pointer and never changes focus. A buffer
wheel moves the viewport and clamps the cursor only when visibility requires it.
A list wheel moves its viewport without selecting or activating a row. One wheel
tick maps to three configured rows. A buffer wheel down never moves the view up,
and it can bring the last line to the top row. A drag below the window stops
when the last line reaches the bottom row. Every list motion key brings the
selection back into view, also when the motion resolves to the row that is
already selected.

A left click focuses its target. It positions a buffer cursor or selects a list
row. A sidebar double click activates the selected entry. A buffer drag begins a
characterwise Visual selection at the press position and updates its head. A
drag outside visible text clamps to the nearest visible text cell. Each edge
drag event scrolls by no more than one configured wheel distance. No drag timer
or unbounded loop exists.

A press on a published layout border starts a border drag instead. The border
takes the press before the region that holds it, so the press moves no cursor
and changes no focus. The drag then moves that border with the pointer.
[`windows.md`](windows.md) owns the border rule, the axis choice at an
intersection, and the resize primitive.

Drag capture owns one target. Release, resize, non-pointer input, lost target,
or overlay ownership change cancels it. A change of the dragged buffer text,
such as a reload or a format, cancels it too. A selection that the drag already
made stays inside the new text. A wheel event scrolls the window and does not
cancel the drag. Pointer motion, drag, and wheel events coalesce only when they
are consecutive and immediately ready. Two drags merge only when they hold the
same button, so one gesture never reports a position under another button. A
press and a release bound a gesture and never merge, so a drag never merges
across the anchor it is measured from. A returned event includes at most 255 raw
events, because the tick count of a wheel event is one byte. No other bound
exists, and a scroll stops at the end of the buffer. The source retains one
first nonmatching event, so it never changes event order.

`MemoryEditor` and `WorktreeEditor` expose the same terminal-neutral text
click, wheel, and drag input. Facade pointer dispatch is independent of host
key-binding arbitration.


## Editor Modes

kvim has five modes:

- Normal: motions, operators, and commands act on the buffer.
- Insert: printable keys insert text through edit transactions.
- Visual: a characterwise selection follows the cursor.
- Visual Line: a linewise selection follows the cursor.
- Visual Block: a rectangular selection follows the cursor.

The mode is one typed value. A mode change resets pending input. Each Visual
mode keeps its own selection anchor. `Esc` and `Ctrl-C` both return to Normal
mode from every other mode, because the reference configuration maps `<C-c>` to
`<Esc>` in each of them.

The three Visual modes switch between each other. The key that enters a Visual
mode from Normal mode also switches into it from another Visual mode. The key of
the active Visual mode returns to Normal mode:

| Key | Visual | Visual Line | Visual Block |
|---|---|---|---|
| `v` | Normal | Visual | Visual |
| `V` | Visual Line | Normal | Visual Line |
| `Ctrl-V` | Visual Block | Visual Block | Normal |

A switch between two Visual modes keeps the selection anchor. Only the shape of
the selection changes, so `V` in Visual mode selects the complete lines that the
existing anchor and cursor cover.

The command line is an input context, not a mode. The file-tree sidebar and the
confirmation are input contexts too. See the sections below.

### The Insert Session

One Insert session runs from the entry into Insert mode to its end. The session
is part of the Insert mode value. So no code leaves that mode and keeps a count,
a pending block insert, or an open undo step. The behavior follows the reference
Neovim.

- The session is one undo step. A change that the session did not type, such as
  the answer of a formatter or of a language server, joins that step.
- A cursor move inside the session starts a new step with the next input. An
  arrow that moves, `Home`, `End`, a click, and a wheel that moves the cursor do
  so. `Ctrl-W` that removes text also starts a new step. `Enter`, `Backspace`,
  a paste, and a save do not.
- After a cursor move, the session is a plain insert. Its count and its earlier
  input do not repeat.
- `Esc` and `Ctrl-C` run the input again for the count of `i`, `a`, `I`, `A`,
  `o`, and `O`. Each further `o` or `O` opens one more line. Then the cursor
  moves one character to the left, except at the first column.
- A session that ends without `Esc`, such as at a buffer switch, runs no count
  and no block insert. `.` can still repeat its change.
- The session records its input as actions, not as the resulting text. A count
  and `.` therefore run `Enter`, `Backspace`, and `Ctrl-W` again at the new
  place. A replayed line break takes the indent of the previous line.
- A count, a block insert, and `.` apply completely as one transaction, or they
  change nothing. The buffer byte limit bounds them. The record of the input has
  the same bound, and `.` refuses a change whose input passed it.

A reload replaces the buffer, so the next input starts a new undo step and a
pending block insert writes no other row.

An automatic indent that the user does not use goes away, as in the reference
Neovim (D-007). `o`, `O`, `Enter`, and a linewise change write such an indent.
The session holds it as one value until the next input, a cursor move, or its
end uses it.

- Typed or pasted text keeps the indent. `Backspace` shortens it, and the rest
  stays unused.
- `Enter` removes the blanks from the line that it leaves.
- `Esc`, `Ctrl-C`, a buffer switch, and a cursor move to another line remove the
  indent of a line that holds nothing else.
- A cursor move inside the line keeps the blanks. `Home` and `End` do so also
  without a move.
- The removal joins the undo step, so a count, `.`, and a block insert see it.

The session removes no other blanks.

## Binding Scopes

`BindingScope::Confirmation` publishes the current input owner. The dialog
facade resolves each confirmation key and pointer event before the mapping
registry. This scope has no free-text fallback and no confirmation binding
table.

The mapping registry is generic over command identity, scope identity, and
surface identity. One binding names command ownership as host or surface. The
resolver evaluates the active overlay, host-global, and focused-surface scopes
in that order. A scope declares whether printable input falls back to typed text
and which owner receives it.

The editor context reports when `d`, `c`, or `y` waits for its target. Shared
dispatch still resolves motions, linewise operator commands, text-object starts,
and cancellation from the registry. The editor semantic reducer is the one owner
of the waiting operator, its count, and its register. It passes them together
with the completed command to the editor, which holds no operator between two
inputs. The reducer does not resolve another key sequence.

The sidebar scope holds no leader sequence. Count digits are resolved surface
commands, so its reducer can apply `5j` or `12G`. The sidebar owns focused
surface commands while it holds focus. Host-global and overlay scopes retain
their higher precedence.

The picker scope holds no count, because its typed-text fallback owns a digit.
The picker reads that query through one prompt, and its own table answers before
the query takes the key. The table holds the chords below alone, so every
printable key still reaches the query.

The float-scroll scope holds the scroll steps of an open language float that
hides rows. The float is decoration over the focused scope, so the session asks
this table before it resolves a key there. A key that this table binds moves the
float. Every other key closes the float and then resolves in the focused scope.
A float that shows all of its rows binds no key, so every key closes it. The scope
holds no count and no text fallback. See
[Language Floats](#language-floats).

## Command Line

`:` opens the command line from Normal mode. The command line reads one line of
text and runs one command. kvim does not implement the Ex grammar. It accepts
this fixed set only:

| Command | Effect |
|---|---|
| `:w[rite]` | Save the active buffer |
| `:w[rite]!` | Save the active buffer over a changed or a read-only file |
| `:w[rite] <path>` | Name a buffer without a file, or write a copy of a named buffer |
| `:w[rite]! <path>` | Do the same, and replace a file that exists |
| `:q[uit]` | Close the focused window; the last window refuses while any buffer holds unsaved changes |
| `:q[uit]!` | Close the focused window and discard its unsaved changes; the last window then shows the next unsaved buffer |
| `:qa` | Quit; refuse while any buffer holds unsaved changes |
| `:qa!` | Quit and discard every unsaved change |
| `:wq` | Save the active buffer, then close the focused window |
| `:wq <path>` | Do `:w[rite] <path>`, then close the focused window |
| `:wq!`, `:wq! <path>` | Do `:w[rite]!`, then close the focused window |
| `:x[it]`, `:x[it]!` | Save only a modified buffer, as `:w` or `:w!`, then act as `:q` |
| `:wa[ll]`, `:wa[ll]!` | Save every modified buffer, as `:w` or `:w!` |
| `:wqa[ll]`, `:xa[ll]` | Save every modified buffer, then act as `:qa` |
| `:e[dit] <path>` | Open one file in the focused window |
| `:e[dit]` | Read the file of the focused window again, after a confirmation of unsaved changes |
| `:e[dit]!` | Discard the unsaved changes of that buffer and read its file |
| `:rec[over]` | Ask again about the recovery records of the active file (D-005) |
| `:l[ogs]` | Open one snapshot of the editor log in a new buffer |
| `:d[iagnostics]` | Open the host report of this machine in a new buffer |
| `:<number>` | Move the cursor to that line |

Each command declares one full name and the shortest abbreviation that names it.
The square brackets hold the optional part of the name, so `:q[uit]` accepts
`:q`, `:qu`, `:qui`, and `:quit`. Every length between the declared minimum and
the full name reaches the same command. The `!` variant follows the name, so
the parser accepts `:quit!` where it accepts `:q!`. This rule names what the
parser reads, never what the completion offers. The completion offers a `!`
variant only while the typed text already holds the `!`. See the Command Line
Completion section below.

The declared minimum names the command, and the shortest unique prefix does not.
`w` starts both `write` and `wq`. The minimum of `write` is one character, so
`:w` saves the buffer and never becomes ambiguous. `wq` declares its two
characters as the minimum and keeps its own name. `wq` has no longer name.

The declared minimum is a promise. A shorter minimum breaks no command line, but
a longer one breaks a command line that already works.

The command line rejects every other input with a concise message. It accepts an
abbreviation of a name in the table above only, so a name that no row declares
stays unknown.

`Esc` cancels the command line and restores the previous mode. An open candidate
list takes that key first, so the cancel of the line follows the cancel of the
list. See the Command Line Completion section below. The command line holds a
bounded query length. `:w` and `:e` use the same save and open path as their
bound keys. See [`files.md`](files.md).

`:e` asks before it discards unsaved changes. The question names the buffer. The
answer `y` performs the action, and every other answer keeps the buffer and its
unsaved changes. `:e!` asks nothing.

`:q` closes a window freely while another window stays open, because the buffer
stays loaded. On the last window, `:q` refuses while any open buffer holds unsaved
changes, and it names the first one (D-003). `:q!` discards the changes of the
focused buffer when no other window shows it. On the last window, it then refuses
and shows the next unsaved buffer, if one exists. `:qa!` discards every change and
quits (D-008). `:wq` saves the active buffer and then follows the `:q` rule. A
quit asks no question. [`files.md`](files.md#saving) owns the refusal texts and
the discard. It also owns the rules of `:w <path>`, and
[`files.md`](files.md#external-change-detection) owns the question of a save over
a file that changed on disk.

`:wqa` quits only when no buffer holds unsaved changes after its writes. A
file that the user keeps, a failed save, and a buffer without a file therefore
keep the editor open.

A name that kvim does not know answers `unknown command: <name>`. A known name
with an argument that it does not take answers `:<name> takes no path` or
`:<name> takes no !`.

#### Typed Paths

The path of `:e[dit]`, `:w[rite]`, and `:wq` expands as in Neovim. One rule in
`kvim-input` serves the three commands and their completion.

| Typed form | Value |
|---|---|
| `~` alone, or before `/`, at the start | The home directory |
| `$NAME`, `${NAME}` | The value of that environment variable |
| `%` | The file of the focused buffer, below the root |
| `%:h`, also repeated | The directory of that file |
| `\` before a space, `%`, `#`, `$`, `~`, or `\` | That character |

A variable without a value, and `~` in any other place, stay as they are. A
value expands no second time. `%` without a file, and every other modifier of
`%`, refuse the command. `#` is an ordinary character. The result obeys the root
rule of every path.

The `kvim` binary passes the lookup of the variables to the library. A host of
`kvim-embed` passes its own, and without one no variable expands. A path that a
host passes in a call is not typed text, so nothing in it expands.

`:l[ogs]` opens one snapshot of the editor log in a new buffer. That buffer is an
ordinary scratch buffer. The user reads it with the normal motions, searches it,
yanks from it, edits it, and closes it. An edit of the buffer changes no log
entry, and a later report changes no open snapshot. A second `:logs` opens a
second buffer that holds the log of that later moment. The command reads editor
state only, so it performs no filesystem work. [`windows.md`](windows.md) owns
the log, its bounds, and the shape of one entry.

`:d[iagnostics]` opens the host report of this machine in a new buffer. The
report names every external program that kvim runs and whether the host holds
it. `kvim --diagnostics` prints the same report before the editor starts, and
one builder serves both. That buffer is an ordinary scratch buffer, as the log
buffer is.

The report reads the executable search path, which is filesystem work. So the
command starts one bounded background probe. The event loop reads no path. The
message line reports that the probe runs, and the editor stays fully usable
while it runs. The buffer opens when the probe answers. A second
`:d[iagnostics]` starts no second probe while one runs. A failed probe opens no
buffer and reports the outcome. [`architecture.md`](architecture.md) owns the
report and its bounds.

### Command Line Completion

The command line completes a command name and the path argument of `:e[dit]`,
`:w[rite]`, `:w[rite]!`, `:wq`, and `:wq!`. It reads these keys:

| Keys | Effect |
|---|---|
| `Tab` | Write the next candidate into the line |
| `Shift-Tab` | Write the previous candidate into the line |
| `Esc` | Close the candidate list and restore the typed text |
| `Ctrl-C` | Close the candidate list and restore the typed text |

The completion writes the selected candidate into the line, so the line always
shows the command that `Enter` runs. The candidate list holds a bounded number
of candidates, and one candidate is one command name or one path.
[`files.md`](files.md) names that bound.

The candidates stay anchored to the text that the user typed, so one cycle never
narrows them. A forward cycle past the last candidate wraps to the first one. A
backward cycle past the first candidate wraps to the last one. A `Shift-Tab` that
opens the completion selects the last candidate.

A text that matches more than one name opens a candidate list above the message
line. A text that matches one name writes that name and opens no list. A text
that matches no name changes nothing and reports nothing. See
[`windows.md`](windows.md).

The completion offers the full name of a command and never an intermediate
abbreviation. So one cycle shows the whole name and the list stays short. It
matches the full name by its prefix, so `q` offers `qa` and `quit`, `e` offers
`edit`, and `w` offers `wq` and `write`. Neither `wq` nor `write` is a `!`
variant, so the prefix `w` offers both names.

The completion offers no `!` variant that the user did not type. A `!` variant
discards unsaved changes and asks nothing, so `Tab` on `q` must never reach
`quit!` or `qa!`. A `!` at the end of the typed text is a deliberate choice. The
completion then serves that text, so `q!` offers `qa!` and `quit!`, and `qu!`
offers `quit!`. The
completion offers a name that the parser accepts only, so a command without a
`!` variant never reaches the list with one. `w!` therefore offers no candidate.
A line number is no name, so a line of digits offers no candidate.

`Esc` closes an open candidate list and restores the text that the user typed. A
second `Esc` then cancels the command line. One typed character and one
`Backspace` both close the list and keep the line as it is shown. So the next
completion reads the new line. A key that the command line does not read changes
nothing and leaves the list open.

`crates/kvim-input/src/command_line.rs` holds the name table beside the parser,
so one new command needs one new row and no new completion code.

#### The Path Argument

A blank after the command name ends the name and opens its argument. So a line
with a blank completes a path instead of a name. `:e[dit]`, `:w[rite]`,
`:w[rite]!`, `:wq`, and `:wq!` take a path, so every other line with a blank
offers no candidate. `:e!` reloads the buffer and takes no path. The parser owns
this rule beside the name table, so the parser and the completion can never
disagree.

The completion expands the typed path first, and it writes a candidate with the
escapes that keep its name.

The candidates are the workspace files that the file picker offers. The
completion ranks them with the scorer of the picker, so one fuzzy rule serves
both. `:e src/ma` therefore offers the same files in the same order as the
picker query `src/ma`. See [`files.md`](files.md).

A candidate keeps the command name that the user typed, so `:e src/ma` completes
to `:e src/main.rs` and `:edit src/ma` completes to `:edit src/main.rs`.

The workspace walk that finds the files runs on the bounded worker service. The
line asks for that walk when it first holds a path argument, so a line without
one asks for nothing. One open command line then starts exactly one walk, and
every later character of that line starts no second walk. The command line
therefore never waits for the filesystem, and the user keeps typing while the
walk runs. `Tab` before the result arrives offers no candidate, changes nothing,
and reports nothing, exactly as a text that names no command. A cancelled or
timed out walk leaves the command line in that same state. The next `Tab` after
the result arrives offers the files.

Every candidate comes from a walk that starts at the workspace root, so no
candidate reaches outside that root.

## The Prompt Line

One prompt line serves the command line, the search prompt, the picker query,
and the four file-tree prompts: add-file, add-directory, rename, and the tree
search. Every one of them holds a cursor. The line holds the text and one cursor
position. The position counts characters, because a character is the unit that
a reader inserts and deletes. It is never larger than the number of characters
of the text, so it always names a character boundary. The terminal counts
cells, so the drawing converts the position once, where the width of a
character is known.

`kvim_input::EditedLine` holds that text and that position, beside the
`PromptEdit` vocabulary that edits it. The prompt of this editor is that line
plus its kind and its candidate list. So a host reaches the identical rules and
writes no second line. `EditedLine::apply` answers every edit below and reports
one `LineChange`. See [`embedding.md`](embedding.md).

Every edit of the line applies at that position:

| Edit | Effect on the text | Effect on the position |
|---|---|---|
| A printable key | Write the character before the position | One character forward |
| `Backspace` | Remove the character before the position | One character back |
| `Ctrl-W` | Remove the word before the position, and the blanks before that word | Back over every removed character |
| `Left` or `Ctrl-B` | Change nothing | One character back |
| `Right` or `Ctrl-F` | Change nothing | One character forward |
| `Ctrl-Left` | Change nothing | To the start of the word before the position |
| `Ctrl-Right` | Change nothing | To the start of the word after the position |
| `Home` or `Ctrl-A` | Change nothing | Before the first character of the line |
| `End` or `Ctrl-E` | Change nothing | After the last character of the line |
| `Tab` or `Shift-Tab` | Write the candidate over the whole line | After the written candidate |
| `Esc` or `Ctrl-C` over an open candidate list | Restore the text that the reader typed | After the restored text |
| `Enter`, `Esc`, or `Ctrl-C` | Close the prompt | The position closes with it |

The bound of the line counts the whole line, not the text before the position.
So an insert in the middle meets the same limit as one at the end.

`Backspace` on an empty command line, search, picker, add-file, add-directory,
or tree-search line cancels that prompt, like Vim. `PromptKind` publishes this
policy through `cancels_on_empty_backspace`, so hosts apply the same rule. Rename
is the exception. Its empty line stays open so a reader can clear its seed before
entering a replacement name. The empty line alone decides the cancellation rule,
and not the position. A `Backspace` at the start of a written line removes
nothing and keeps the prompt open. `Ctrl-W` never closes a prompt, because a host
can bind that chord for its own purpose.

Every motion takes a key that a terminal reader already presses. The arrow keys,
`Home`, and `End` move as they do in every terminal line editor. `Ctrl-B`,
`Ctrl-F`, `Ctrl-A`, and `Ctrl-E` are the readline chords of every shell.
`Ctrl-Left` and `Ctrl-Right` already name the two word motions of the editing
scopes. The terminal layer folds the macOS `Option` arrows into them. So the
prompt line reuses that pair. See [Motions](#motions).

The preset binds every motion in the prompt scope alone. A host that binds one
of these chords in its own global scope therefore wins that key. The resolver
evaluates a host-global scope before a focused one. Such a host keeps the plain
key of the same motion and loses the chord. `Ctrl-A` and `Ctrl-E` are the two
chords that a host is most likely to hold, and `Home` and `End` reach the same
two positions. This is the documented precedence of
[Binding Scopes](#binding-scopes) and not a defect of the prompt.

A motion stops at the end that it names and never wraps to the other end. So a
reader who holds a motion key down reaches a stable position. A motion changes
no text, so it changes no completion candidate and no picker result.

The backward word motion lands where `Ctrl-W` cuts, so the two keys always name
the same word. The forward word motion is its return. A terminal reader presses
the two arrow chords as one pair. A prompt that bound only one half would strand
a reader who moved back too far.

A confirmation dialog holds a focused named choice, not a text cursor. Its
navigation keys move through choices with wraparound. Its direct keys answer or
cancel it: `Enter`, `Esc`, and `Ctrl-C`, as described in the Confirmation
section below. It holds no count and no key sequence, so it never takes the key
of a pending operator or pending count. Opening it resets pending input, exactly
as opening a prompt does.

A completion writes its candidate over the whole line, so the reader continues
after that candidate, as they do in Vim and in readline. The restore of a
cancelled completion replaces the whole line as well and follows the same rule.

A motion therefore leaves an open candidate list open, because the motion
changes no text. The next `Tab` writes the whole line again and returns the
position to the end of it. A reader who moved the position and then completed
meets that jump. It follows the rule above, and no second rule holds it.

A new prompt places its position after the text that it starts with, so a reader
continues where the seed ends. One seed answers both what the line starts with
and where the position starts, so no caller decides that twice. The rename
prompt is the one exception. It opens with the position at the end of the stem,
before the extension. A reader edits the stem more often than the extension. See
`docs/files.md`.

## Confirmation

A destructive action opens a bounded popup dialog, not a message-line prompt.
`kvim-ui` owns the generic action-agnostic dialog. It shows a wrapped question,
an optional bounded body, and explicit named choices. Each choice has a
caller-owned stable identity and may have one unique direct key. The safe choice
is the default and receives initial focus. Kvim keeps `y`, `yes`, `n`, and
case-insensitive direct-key compatibility where required; its safe default is
No when the existing confirmation means default-No. Kvim maps the answer to its
private `ConfirmedAction` in `kvim-tui`.

The choice table reads these keys:

| Keys | Effect |
|---|---|
| Declared direct choice key | Answer that choice immediately |
| `Enter` | Answer the focused choice |
| `Esc` | Answer the safe cancel choice |
| `Ctrl-C` | Answer the safe cancel choice |
| `h`, `k`, `Left`, `Up` | Focus the previous choice |
| `j`, `l`, `Right`, `Down` | Focus the next choice |
| Pointer motion over a choice | Focus that choice |
| Primary pointer press over a choice | Answer that choice |
| Any other input | Consume it without changing background state |

Previous and next movement wrap between the first and last choices. Direct
choice keys take precedence over motion aliases. Pointer hit-testing reads only
the published dialog placement and its exact choice rectangles. The dialog
owns all input while it is open. No key or pointer event reaches the prompt,
editor, host-global binding, or background surface, and pointer input is never
required to answer it. At most one confirmation is open.

The dialog validates named bounds for the question, optional body lines, choice
count, choice labels, direct-key set, and popup rectangle. Invalid or oversized
public input returns a typed refusal; it is never silently truncated. A narrow
body that cannot hold the popup returns the same typed refusal. The generic
dialog draws no other form. kvim then asks in rows at the bottom of the editor
([`files.md`](files.md#questions-in-a-small-window)). The popup stays inside the
body area supplied by the owner, so host chrome remains uncovered unless the
host includes it in that area. See [`windows.md`](windows.md) and
[`embedding.md`](embedding.md).

At most one confirmation is open. A second request while one waits is refused,
and the open dialog keeps its choices and focus.

The question about a changed file has stricter keys, as in Neovim. Only `y`
writes. `n`, `Esc`, and `Ctrl-C` keep the file. `Enter` and the focus keys
answer nothing. A pointer press on a choice answers it.
[`files.md`](files.md#external-change-detection) owns that question.

Every confirmation follows an action of the user. A key opens most questions.
The overwrite question opens when the worker reports that the destination holds
an entry, because the terminal event loop reads no filesystem state. That report
belongs to the operation that the user asked for, and the user waits for it.

No unsolicited background event opens a question, so a watcher burst and a
language server reply never take the key of a user who types. The recovery
question follows an open or a focus change of the user, and it waits while the
user types (D-005).

## Semantic Commands

A semantic command describes intent. Examples are: move the cursor, delete a
range, paste a register, save the buffer. Others focus a window, resize a
window, open a picker, toggle a comment, or go to a definition. A command
carries typed arguments, such as a count or a motion, never a key value.

Each command has a stable identifier and a short label. The which-key overlay
and any help output derive their text from these labels.

## Host Composition

`WorktreeBindingModel` projects bounded host-global, host-leader,
focused-context, and kvim manifest bindings into one validated generic
registry. Host-global receives first refusal through `DispatchContext`.
Chat focus excludes editor groups. Editor focus includes host and active editor
groups.

Every opaque host command publishes bounded owner and semantic group labels.
The same registry supplies dispatch, idle hints, pending continuations, and
interrupting host-command hints. Duplicate sequences and strict-prefix
collisions are typed construction errors after deterministic sorting. No
registration order chooses a winner.

## Mapping Registry

The mapping registry maps a bounded key sequence to a generic command identity,
scope, surface, ownership, label, and metadata. One sequence can appear in
several scopes with different commands.

The registry validates itself at construction. It rejects a duplicate sequence
inside one scope and ownership layer. It rejects a sequence that is also a
strict prefix of another sequence in the same effective scope when both would
resolve. It rejects an empty sequence and a sequence above the pending-key
maximum.

Registry snapshots are immutable and shareable. The registry is the only source
for dispatch, conflict checks, help, and which-key. Kvim exports its default
mode bindings as contributions to the shared registry and keeps no private
mapping table. The standalone executable still loads no configuration file. See
[`settings.md`](settings.md).

## Shared Dispatch

One resolver belongs to one composed interface instance. Pending static sequence
state belongs to that resolver, not to an editor. The resolver accepts bounded
key and paste input, elapsed time, active scopes, and one
`InputContextSnapshot` for each focused surface.

Resolution returns one of these typed outcomes:

- host command,
- surface command,
- interrupted command, which cancelled a pending sequence,
- typed text for one owner,
- pending sequence,
- unsupported input,
- unbound input,
- cancelled scope, which unbound input ended.

Unsupported modified terminal input never degrades into an unmodified binding.
Paste follows the focused scope's typed-text owner and remains bounded. Focused
unbound and unsupported outcomes remain addressed surface inputs while that
surface reports semantic pending state.

The resolver evaluates the overlay scope, the host-global scope, and the focused
scope in that order. It walks this order for every key of a sequence, not only
the first. The first scope that completes a key wins. When no scope completes
it, the first scope that can extend it owns that key. The owning scope can
therefore change from one key to the next.

Before this evaluation order spanned every key, a host-global binding that
shared kvim's leader could silently swallow kvim's own leader bindings. The
host-global scope precedes the focused scope in evaluation order. It always
armed the prefix first. Every further key then resolved in that scope alone.
The resolver now re-evaluates the scope order at every key. kvim's own leader
bindings therefore resolve correctly beside a host-global binding under the
same prefix.

A third pass follows those two passes. When no scope completes the sequence and
no scope extends it, the resolver reads the pressed key alone. It reads that key
against every scope that precedes the scope which armed the pending prefix, in
scope order. The first of those scopes with a complete binding for that one key
cancels the sequence and runs its command.

The third pass reads the pressed key alone. It never reads a longer sequence
that starts with that key. Such a key would cancel the sequence of the reader
and run no command, which is worse than an unbound outcome.

A host-global escape therefore leaves a focused surface at any moment. The scope
that owns the pending prefix, and every scope after it, interrupt nothing. An
editor key therefore never interrupts an editor sequence, so `d` and then `x`
still aborts the operator, exactly as Vim aborts it. A context with one scope
holds no preceding scope, so it resolves exactly as it resolved before.

The interruption cancels the pending key prefix of the resolver only. The
surface owns its count, its operator, its register, and its text object. The
dispatch outcome names the interruption, so the owner of that state resets it
before it runs the command. The semantic reducer of the editor does this itself.
See [Reset Rules](#reset-rules).

The standalone editor reaches no interruption. It is its own host, so its
context declares no host-global scope. Its only overlay scope is the picker
table, above a prompt focus, and the prompt table binds one key at a time. No
prompt key therefore arms a pending prefix, so no scope ever precedes the owner
of one. An interruption is a host path alone.

The which-key hints of a pending prefix span the same scope order. Each hint
names its scope. Every hinted key resolves to some scope's binding. Two scopes
can hint the same key with different commands. The earlier scope in the order
wins that collision. See [Leader And Which-Key](#leader-and-which-key).

A text fallback takes the first key of a sequence only. A key that breaks a
started sequence types no text.

The focused scope decides last. When no scope of the order took the input and
no text fallback took it either, the scope's own `UnboundInput` declaration
names the outcome. `UnboundInput::Ignored` keeps the unbound outcome, and every
scope holds that value by default. `UnboundInput::Cancels` states that such
input ends the scope, and the resolver reports a cancelled scope instead.

The declaration sits beside the text fallback in the published
`InputContextSnapshot`, so one scope states both facts in one place. The test
runs after all three passes and after the text fallback, so it changes no
precedence. A binding of any scope still wins, an extension of the pending
prefix still wins, and an interruption from a preceding scope still wins. Only
the input that nothing took reaches the declaration.

`BindingScope::RegisterSelection` is the one scope of kvim that declares
`UnboundInput::Cancels`. It binds no key and waits for one register name, so any
input that neither a binding nor its text fallback takes ends it. The rule
belongs to the scope, not to the editor. So a host that composes its own scopes
states the same rule for a scope of its own.

The scopes that declare a text fallback are Insert mode, prompts, and the
register selection. Each one names the focused surface as its text owner. The
prompt scope holds its own small binding table for keys that type no character.
So `Enter`, `Esc`, `Ctrl-C`, `Backspace`, `Tab`, and `Shift-Tab` are ordinary
bindings. The confirmation is not a text fallback: its named choices and
navigation own its complete input contract.

After every command, text, paste, unbound, unsupported, or cancellation input,
the editor returns an `InputContextSnapshot`. It contains mode, operator phase,
count phase, register phase, text-object phase, prompt phase, text fallback, the
unbound-input declaration, and a generation.

Every context-state change increments the generation. A generation change
clears a pending static prefix. Focus, mode, or overlay-stack changes also clear
the resolver's pending sequence.

The text-object phase mirrors the resolver's own pending prefix, so it publishes
no new generation. A new generation would clear the very prefix that produced
the phase. Typed text changes no phase, so it keeps the generation as well.

Closing an overlay reveals the previous scope from the same immutable registry.
It does not rebuild the registry.

Before focus, mode ownership, or overlay ownership changes, the workspace
composer can return `CompositionEffect::CancelPending { surface, transition }`.
The host applies it to the addressed surface and returns the reset snapshot.
Only then can the composer commit the transition. See
[`embedding.md`](embedding.md).

## Counts And Sequences

Count digits are surface commands. The registry binds `1` through `9` in every
scope that accepts a count. The editor semantic reducer composes them with
operators and motions after shared dispatch. `0` carries no count command,
because it is the first-column motion until a count is already open. The reducer
reads that motion as the zero digit while a count is open. So `10j` moves ten
lines, and `0` alone still reaches the first column.

A register selection is a surface command as well. `"` reaches it in Normal mode
and in the three Visual modes. The register-selection scope then converts the
next printable key into the register name through its text fallback. The scope
declares `UnboundInput::Cancels`, so any input that its text fallback does not
take ends the selection. A printable key that names no register ends it too,
because the reducer validates the name that the text fallback delivered.

The count maximum is 999,999,999. Count composition saturates: a count above the
maximum runs as the maximum, and no digit is dropped, as Neovim clamps its count.

Count digits, register selection, operator start, and text-object start are
grammar-prefix transitions. They do not complete a semantic operation. A
selected register applies to one completed semantic operation.

A count belongs to Normal mode, the three Visual modes, the operator-pending
scope, and the file-tree sidebar. Insert mode holds no count, because a digit is
buffer text there. The `input` module owns this rule, so no other module filters
digit keys.

The semantic reducer keeps operator state through count and motion commands, so
`d2w` deletes two words. A count before the operator multiplies with the count
before the motion, so `2d3w` deletes six words. A count above the maximum runs as
the maximum, so `d99999999999j` deletes to the end of the buffer, as it does in
Neovim.

The resolver classifies each pending sequence as a complete match, a valid
prefix, a cancel, or no match. A pending sequence holds at most 50 keys, as one Neovim mapping does.

A pending sequence has no deadline. It waits for the next key for as long as the
user needs. The registry already rejects a sequence that is both a complete
match and a strict prefix of a longer sequence in the same mode. So no ambiguity
remains that a timer could resolve. A deadline would only abandon the sequence
and hide the which-key overlay while the user still reads it.

`Esc` and `Ctrl-C` cancel pending input. The cancel works in every mode and at
every depth of a pending sequence. It clears the pending keys, the pending
count, and the which-key overlay. It changes no buffer text and no mode. With no
pending input the same key reaches the registry, so it still returns to Normal
mode.

The resolver is clock-independent: it never reads a clock. The event loop
supplies the elapsed time with each resolution request. That time serves the
which-key delay only, which keeps resolution deterministic and testable.

The count maximum and the pending-key maximum belong to `EditorSettings`. See
[`settings.md`](settings.md).

## Leader And Which-Key

Space is the leader key in Normal, Visual, and Visual Line modes. Space starts a
pending sequence. It does not insert a space in these modes. In Insert mode
Space inserts a space.

The which-key overlay lists one level at a time. It shows the distinct next keys
that may follow the current pending sequence, never a complete sequence. At the
prefix `Space` it therefore shows `c`, not `c f`. Pressing `c` then shows only
the keys that follow `c`.

A next key that reaches exactly one command shows the label of that command. A
next key that reaches several commands shows a group marker with the number of
distinct commands behind it, in the form `+3 commands`. Two sequences that reach
the same command therefore count once. which-key.nvim marks a group the same
way, with a `+` prefix. The rows follow the key order of the registry, so the
overlay is deterministic.

The hints of a pending prefix come from every scope that extends it. The scope
order is the overlay scope, the host-global scope, and the focused scope,
without repetition. Each hint names its scope. A host can group or style a
host-global hint apart from a focused-surface hint. Every hinted key resolves
to some scope's binding when pressed. Two scopes can hint the same key with
different commands. The earlier scope in the order wins that collision. This
list shows an extension of the pending prefix only. A complete one-key binding
in another scope, such as a host-global escape, does not extend this prefix.
It does not appear here.

`Resolver::idle_which_key` publishes a second list for that gap. A host calls
it with no pending prefix. The list answers before the reader presses any key.

The list holds one entry for each distinct first key of every scope of the
context. The entries follow scope order. Each entry names its scope.

The list does not fold a key across two scopes. A key bound in two scopes
yields two entries. The earlier scope in the order answers when the reader
presses that key. A key that only starts a longer sequence still gets one
entry, because the reader can still press it.

The idle list ignores the which-key delay. It also ignores the overlay state
of the pending view. A reader can ask what to press at any time, not only
after a wait.

The list names a host-global escape, such as the key that returns focus to an
embedding host. A complete one-key binding never extends any prefix. Only the
idle list shows it.

`WorkspaceComposer::idle_which_key` publishes the same list to a host that
composes its workspace through the composer. It builds the context from the
composer's own overlay ownership, host-global scope, and input-owning surface.
So the listed keys and the keys that a press reaches never disagree. The overlay
pages the idle list and has no bound of its own, so a host reaches every row of
it. See [`embedding.md`](embedding.md).

`WhichKeyView::interruptions` publishes the third list. A host calls it while a
prefix is pending, beside `WhichKeyView::hints`.

The two lists of a pending prefix answer two different questions. The hints
name the keys that continue the sequence. A press of such a key completes the
sequence or extends it further. The interruptions name the keys that abandon
the sequence. A press of such a key drops the pending prefix and runs the
command of a preceding scope.

The interruption list holds the complete one-key bindings of every scope that
precedes the scope owning the prefix, in scope order. Each entry names its
scope.

A key that only opens a group of a preceding scope stays out of the list. The
third pass reads the pressed key alone, so such a key runs no command. Every
published key therefore runs at that moment.

One key can stand in both lists. The hint wins, because the resolver completes
and extends the pending sequence before it tests an interruption. The overlay
must not promise the command of the preceding scope for such a key.

Two preceding scopes can bind the same key. Each one contributes its own entry,
exactly as the idle list keeps both. The earlier scope in the order answers.

A prefix that the first scope of the order owns publishes an empty interruption
list. A context with one scope publishes an empty list as well.

The interruption list stays short. It holds the complete one-key bindings of at
most two preceding scopes, and the largest scope of kvim's own preset holds 76
of them. A host that draws both lists in one overlay must still respect
the overlay, which pages it, because a host declares its own preceding scopes.

A row of the combined overlay carries two independent facts. One is the scope
that holds the key. The other is whether the key continues the pending sequence
or abandons it. `kvim_ui::WhichKeyOverlayRow::icon` marks the scope, because the
scope is a host value that `kvim-ui` cannot enumerate. The host gives one icon
to each scope it draws, the same way it already marks a command group.
`kvim_ui::WhichKeyOverlayRow::key_style` marks the second fact as a style
override for the key text, because `kvim-ui` selects no color of its own. A host
therefore paints an extension and an interruption apart with two styles of its
choosing, without losing the scope icon of either row. A row that sets neither
field draws exactly as a row of a context with one scope and no interruption
draws.

`kvim-ui` renamed `WhichKeyHint` to `WhichKeyOverlayRow` and kept no alias.
`kvim_keymap::WhichKeyHint` keeps its name, because it answers what a key
reaches in a registry, and `ScopedWhichKeyHint` already builds on it. `kvim-ui`
did not choose `WhichKeyRow`, because `kvim_input` already publishes a
`WhichKeyRow` type that pairs one key with its command group. A caller that
draws both rows in one file would then alias one import, which repeats the
problem this rename fixes. `WhichKeyOverlayRow` instead names the row after
`WhichKeyOverlay`, the widget that draws it. A host renames its import from
`kvim_ui::WhichKeyHint` to `kvim_ui::WhichKeyOverlayRow` and changes nothing
else, because the fields and the methods kept their names.

The overlay is generated from the active shared resolver, its pending sequence,
and the same registry used for dispatch. It is never a separate hand-written
list. `keymap` folds the extensions of the pending prefix into these hints. `ui`
owns the bounded widget, its column layout, and its clipping. The interface
layer supplies the final texts, the icons, and the palette colors.

One row reads `key marker icon label`. The key stands first, so every key of
every column forms one narrow left-aligned run that a reader scans down. The
marker column holds one host glyph that points from the key to what it reaches.
The standalone editor supplies `→` for it. A row whose icon is hidden, or whose
group carries no icon, keeps the marker and the alignment. The marker column and
the icon column reserve the same cells in every row.

The content of the hints decides how many columns the band holds. The columns
then divide the band evenly. Every column takes the same slot. The first slot
starts at the left margin of four cells. The last slot reaches the right edge of
the band. The keys and the labels of all columns therefore align, and a short
label leaves the free cells of its slot blank. The column count comes from the
content width of one column, so an even slot is never narrower than that
content. The overlay fills one column from top to bottom before it starts the
next one. It takes only as many columns as it can fill. So no column stays
empty. A terminal that is narrower than one column shows one column, which clips
at the body edge.

The overlay bounds its height twice. It covers at most half of the body band. So
the buffer text around the cursor never disappears behind it. One column holds
at most ten rows even in a tall terminal. Beside its hint rows the overlay keeps
three rows: one blank row above the hints, one blank row below them, and the
footer row. A body band that cannot hold those three rows and one mapping over
its own half shows no overlay.

A list that holds more rows than one frame of columns holds several pages. One
page is one full frame of columns. So the pages cover the list without a gap and
without an overlap. A reader who steps through them meets every row exactly
once. `WhichKeyOverlay::at_page` names the page. It returns the overlay that
owns both the rows and the page. So a page of an earlier list never reaches a
render. A page above the last one draws the last page instead. The number of
pages depends on the body band, and a caller learns it from the render.

The page counts frames of columns, not rows. A first-visible row would repack
every column on every step. The overlay fills one column from top to bottom
before it starts the next one. It would also stop its last window at the end of
the list. So the last step would repeat rows that the reader already met. The
overlay therefore holds a page and not a `kvim_ui::ListViewport`, which moves
one window of lines until it shows a selected item. The overlay holds no
selection. See [`windows.md`](windows.md).

Every render reports one `WhichKeyPlacement`. It names the drawn rows, the size
of the complete list, the drawn page, and the number of pages of that frame. So
a host paints the position. It also knows whether a further step reaches another
page. `WhichKeyPlacement::rows` publishes one `WhichKeyRowPlacement` for each
visible row. Each value names the source hint index and the exact clipped row
rectangle used by rendering. `WhichKeyPlacement::row_at` uses ratatui half-open
containment over those rectangles. Empty and too-small layouts publish no
phantom placement. The overlay draws no position marker of its own.

`WhichKeyOverlay::placement_for` answers that same report before any paint. It
takes the body band and returns the `WhichKeyPlacement` of the overlay's own
page, from a shared reference. A host that writes the page count into the footer
it is about to draw reads the count there first. It does not render the band
once to learn the count and once more to draw the footer.
`WhichKeyOverlay::render` calls the same rule, so the pure answer and the
rendered answer cannot disagree.

The last row of the overlay is the footer. It holds three parts. At the left is
the breadcrumb of the keys that the reader already pressed. At the right is the
legend of the navigation keys. Left of that legend is the note that counts the
hints behind the drawn page, for example `+2 more`. A row that cannot hold every
part drops the note first and the legend second, because the breadcrumb names
where the reader stands.

The reader reaches the counted mappings by typing the next key, or by stepping
to the next page where the host binds that step. The standalone editor draws the
first page only, so its footer keeps the count it always showed.

The breadcrumb reads as the path that the reader walked. It writes the name of
every pending key and separates two keys with one marker, so the prefix
`Space w` reads `␣ » w`. The names come from the one key-label rule, so a
breadcrumb key and a hint key can never disagree.

The legend names the two keys that leave the overlay: `ESC close` and `⌫ back`.
Both act on the overlay itself and reach no command, so they stand apart from
the hint rows above them.

`Backspace` removes the last key of the pending sequence and shows the level
above it. From `Space w` one `Backspace` shows the leader level, and one more
closes the overlay. A pending sequence owns the key wherever it waits. Without
one the resolver takes nothing. So `Backspace` still deletes the character
before the cursor in Insert mode and on a prompt line. It still selects the
parent directory in the file-tree sidebar. `Esc` and `Ctrl-C` close the overlay
and run no command of the level behind it. See the Reset Rules section below.

A composed host applies a narrower precedence rule before ordinary dispatch.
`WorkspaceComposer::reduce` handles a plain, unmodified `Backspace` in this
order: an open overlay, a pending prompt, a pending which-key sequence, and
ordinary resolver dispatch. Overlay and prompt ownership therefore beat pending
prefix back navigation, even if those states unexpectedly coexist. This keeps
prompt-specific empty-`Backspace` policy unchanged: command, search, picker,
add-file, add-directory, and tree-search prompts cancel when empty, while the
rename prompt stays open. Modified `Backspace` keeps ordinary dispatch behavior.
A host repaints after `Composition::WhichKeyBack`: the breadcrumb may have
shortened, or the cleared prefix may have closed the which-key overlay. The
composer performs the pending-sequence step internally; it exposes no general
resolver mutation operation. `WhichKeyOverlay` remains presentation-only
and does not arbitrate physical input or own pending state. See
[`embedding.md`](embedding.md).

`kvim-ui` publishes the footer. `WhichKeyFooter` carries the breadcrumb and the
legend, `WhichKeyLegendEntry` carries one key glyph and its action word, and
`WhichKeyMarker` carries the row marker and its style. The widget names no glyph
and no color of its own, so the interface layer supplies every text.
The legend has no bound of its own, and the footer clips it at its width.
[`architecture.md`](architecture.md) owns the published surface.

Every row carries one icon, which the group of its command selects. The group is
a property of the command. So `input` owns it beside the identifier and the
label. The interface layer owns every glyph and every color. The groups are
search, code, window, buffer, and file tree. Every other command falls to one
default group with one default icon. A key that reaches commands of several
groups also carries the default icon, because one icon cannot name two groups.
The one file-tree icon setting turns these glyphs off together with the tree
glyphs. Without them every column loses the same cells, so the columns stay
aligned. See [`files.md`](files.md).

An invisible key carries the glyph that a reader recognizes, so it occupies one
terminal cell. The glyphs are `␣` for the space key, `↵` for `Enter`, `S-↵` for
`Shift-Enter`, and `⌫` for `Backspace`. The overlay sizes the key column of one
level to the widest name of that level. A written name such as `Enter` would
widen every column beside it and cost the reader a column. The arrow keys keep
their written names. `→` already marks the gap between a key and its label, and
an arrow glyph there would read as a second marker. The tables of this document
name a key by its written form, and the overlay paints its glyph.

A hint row shows the label of the command that its key reaches. Every label
names one command apart from every other one and stays short. A column takes the
width of the widest label of its level. A wordy label therefore widens every
column beside it and costs the reader a column. A changed label changes no
identifier: the stable identifier of a command names it for a later
configuration loader.

The overlay appears after the which-key delay of 500 ms, so a fast key
combination never flashes it. The event loop supplies the elapsed time.

The delay governs the first appearance only. A visible overlay stays visible for
the rest of the pending sequence. Each further key replaces its rows at once,
with no hiding and no second delay. The overlay hides only in three cases. A
command completes. `Esc` or `Ctrl-C` cancels. Pending input resets for another
reason, such as a mode change or a mismatch. A pending sequence keeps the
overlay visible until the user acts, because the sequence has no deadline.

The `input` module owns this rule. The pending state records that the overlay
became visible and keeps that record while the sequence continues.

[`windows.md`](windows.md) owns overlay placement and styling.

## Bracketed Paste And Unsupported Input

The terminal session enables bracketed paste, so one paste arrives as one event
instead of a run of key presses. A terminal reports a carriage return as the
line separator inside that event. `PasteText` converts every `\r\n` and every
remaining `\r` of the block to `\n` before any bound applies. The stored block
never holds a carriage return. The editor applies that block as one edit
transaction and one undo unit. It never runs a binding, an auto-indent rule, or
an abbreviation over pasted text. `PasteText` carries no bound. The target of
the paste bounds the text. A buffer that would pass its byte limit refuses the
paste with the buffer-size message. An open question and an open prompt take the
block first. An open question ignores it. Normal mode owns no text fallback, so
a paste there changes no buffer.

A prompt takes the first line of the block alone, as Neovim does (D-007). This
rule holds for the command line, the search prompt, the picker query, and each
file-tree prompt. A paste never accepts a prompt, so it never runs a command. A
tab and each other control character stay in the text, and the prompt draws them
in caret notation ([`windows.md`](windows.md#one-line-input-fields)).

A terminal that ignores the bracketed-paste request sends the key run instead,
which the editor still accepts.

The terminal reports `TerminalEvent::Unsupported` for input that no binding
accepts: a key that carries an unsupported modifier, and a paste block above
the bound. The editor never removes the modifier and never inserts part of the
block. It resets its pending grammar instead, so a rejected chord can never run
the binding of its unmodified key. The reset drops a waiting operator too.

An empty paste block or a key release names no input and never reaches the
editor. `EventSource` also skips Shift-modified pointer input, so the terminal
can own native selection. Other pointer input reaches the addressed surface
without passing through key-sequence resolution.

## Held Input

Neovim blocks while it reads the clipboard, loads a file, or writes one. kvim
never blocks its event loop. It holds the later input in order and runs it after
the operation (D-017). Input waits for these operations:

- A paste that reads the system clipboard.
- A file that the user or the host opens: a command line, a picker, the file
  tree, or a jump to another file. A host open and the startup file count too.
  An open of a file that is already loaded completes at once.
- A reload that the user asks for: `:e`, `:e!`, and the read of a `:q!` discard.
- A save that closes a window or the editor when it completes, such as `:wq`.
  The wait includes the format before the save.
- A close or a quit that waits for an earlier save.
- A create, delete, rename, copy, or move of the file tree, from the request
  until its result. `Ctrl-C` releases the keys.

Some requests make input wait from the request on: an open, a reload, a close, a
quit, or a tree change. So does a closing save that waits for a file operation
or a save. [`files.md`](files.md#file-operations) owns that order.

The question about a changed file and the question about a taken destination
take the new keys themselves. Held input stays behind such a question and runs
after the answer. A key that the user pressed before the
question was visible was not an answer to it. Such a key must never destroy the
change of another program.

These make no input wait: a plain `:w`, a background check of the loaded files,
and a language request. Git and analysis work, a picker search, and a file that
the host presents make none either.

- The held input is one of these: a key, a terminal paste block, unsupported
  input, or a pointer press, drag, release, or wheel step. It can also be a host
  input: a command, a semantic decision, literal text, a paste, a command line,
  or a file open.
- These do not wait: a resize, a pointer motion, the timers, and the drawing.
  The background answers, a cancellation of pending input, and the file sidebar
  operations of a host do not wait either.
- Held input after an open acts on the new file. After a failed save, it acts in
  the window, which stays open. After the editor ends, kvim drops it.
- Each end of the operation releases the held input, also a failure, a refusal,
  and a timeout. The wait follows from the state of the operation, so no
  separate flag stays set.
- The held input runs one input at a time. The driver drains the outboxes
  between two inputs, so a host must call its dispatch step after each
  completion.
- A held host input answers its caller at once, as applied with no redraw. A
  request that it produces when it runs later reaches the host as one event
  after the replay (`embedding.md`).
- At most `HELD_INPUTS_MAX` (16,380) inputs wait, and the held pastes and
  literals hold at most the byte limit of one file together. A further input is
  ignored. Behind a paste, the message line shows
  `the clipboard does not answer; kvim ignores further keys until the paste ends`.
  Behind a file operation, it shows
  `the file operation is not finished; kvim ignores further keys until it ends`.

[`clipboard.md`](clipboard.md) owns the paste behind the wait.
[`responsiveness.md`](responsiveness.md) owns the bound.

### Ctrl-C While kvim Waits

`Ctrl-C` ends a wait for slow work (D-023, D-024). kvim takes the key before the
held input. It drops the held input.
[`responsiveness.md`](responsiveness.md#waiting-for-slow-work) states the effect
for each wait.

- While input waits, `Ctrl-C` ends the wait in every mode.
- While input does not wait, the key ends background work only in two places.
  They are Normal mode and the file-tree sidebar, with no pending key and no
  pending count. In Insert, Visual, a prompt, a picker, or a pending sequence,
  the key keeps its binding alone.
- A visible question takes the key, and it answers with the safe choice.
- While nothing waits, the key keeps its binding.

## Reset Rules

Pending input resets after:

- a completed semantic operation,
- a sequence mismatch,
- a cancel with `Esc` or `Ctrl-C`,
- an interruption by a preceding scope,
- input that no binding accepts,
- a mode change,
- a focus change,
- an overlay ownership change,
- editor shutdown.

Elapsed time is not in this list. A pending sequence has no deadline, so it
survives until one of the events above ends it.

A static-sequence reset clears pending keys and which-key state. A semantic reset
clears count, operator, register, text-object, and prompt phases as applicable.
Count resets after semantic completion, cancellation, invalid or unbound input,
focus change, mode change, or overlay ownership change. Operator state resets
after semantic completion, cancellation, invalid input, mode change, or focus
change. A selected register resets after one semantic operation, invalid
selection, cancellation, mode change, or focus change.

An interruption resets the count, the operator, the register, and the text
object before its command runs. Each one belongs to the cancelled sequence, so
none of them qualifies the command that a preceding scope binds.

A waiting operator also resets on input and events that bypass the key tables:

- a pointer press, drag, or wheel event,
- a paste block or a run of literal text,
- a switch of the buffer of the focused window,
- a change of the text of that buffer, such as a reload or a format.

Neovim differs in two cases. It reads a click as the motion of the operator. It
keeps the operator through a paste. kvim binds no pointer motion and aborts in
both cases.

Opening or switching a buffer resets the mode and the key context in one step, so
the shown mode and the key resolution always agree.

A reset never changes buffer text and never cancels a running background
request.

Input resolution and semantic reduction are pure. The visible-state owner runs
them on its host event loop, which remains responsive while background work
runs. See [`responsiveness.md`](responsiveness.md).

## First-Release Bindings

This table is the complete first-release binding set, and the registry in
`crates/kvim-input/src/registry.rs` implements it. Every key follows the
standard Vim key for that command.

### Modes

| Keys | Command | Modes |
|---|---|---|
| `i` | Insert before the cursor | Normal |
| `I` | Insert at the first non-blank character | Normal |
| `a` | Insert after the cursor | Normal |
| `A` | Insert at the end of the line | Normal |
| `o` | Open a line below and insert | Normal |
| `O` | Open a line above and insert | Normal |
| `v` | Enter Visual mode | Normal, Visual Line, Visual Block |
| `V` | Enter Visual Line mode | Normal, Visual, Visual Block |
| `Ctrl-V` | Enter Visual Block mode | Normal, Visual, Visual Line |
| `v` | Return to Normal mode | Visual |
| `V` | Return to Normal mode | Visual Line |
| `Ctrl-V` | Return to Normal mode | Visual Block |
| `:` | Open the command line | Normal |
| `Esc` | Return to Normal mode | Insert, Visual, Visual Line, Visual Block |
| `Ctrl-C` | Return to Normal mode | Insert, Visual, Visual Line, Visual Block |

`Esc` and `Ctrl-C` first cancel pending input. They reach the rows above only
while no key sequence and no count wait for completion.

Every motion row below also applies in Visual Block mode. The tables name the
three Visual modes separately only where their behavior differs.

### Insert Text Entry

| Keys | Command | Modes |
|---|---|---|
| `Enter` | Insert a line break | Insert |
| `Backspace` | Delete the character before the cursor | Insert |
| `Ctrl-W` | Delete the word before the cursor | Insert |
| `Tab` | Insert one indent step | Insert |

Every printable key reaches the text fallback of the Insert scope, so only
these four keys carry a command there. Vim, readline, and every terminal shell
delete the word before the cursor on `Ctrl-W`, so Insert mode binds it too. An
embedded editor must not leave that chord to a host prefix.

### Motions

| Keys | Command | Modes |
|---|---|---|
| `h` | Move left | Normal, Visual, Visual Line |
| `j` | Move down | Normal, Visual, Visual Line |
| `k` | Move up | Normal, Visual, Visual Line |
| `l` | Move right | Normal, Visual, Visual Line |
| `Left` | Move left | Normal, Insert, Visual, Visual Line, Visual Block |
| `Down` | Move down | Normal, Insert, Visual, Visual Line, Visual Block |
| `Up` | Move up | Normal, Insert, Visual, Visual Line, Visual Block |
| `Right` | Move right | Normal, Insert, Visual, Visual Line, Visual Block |
| `Ctrl-Left` | Move to the previous word start | Normal, Insert, Visual, Visual Line, Visual Block |
| `Ctrl-Right` | Move to the next word start | Normal, Insert, Visual, Visual Line, Visual Block |
| `w` | Move to the next word start | Normal, Visual, Visual Line |
| `b` | Move to the previous word start | Normal, Visual, Visual Line |
| `e` | Move to the next word end | Normal, Visual, Visual Line |
| `0` | Move to the first column | Normal, Visual, Visual Line |
| `Home` | Move to the first column | Normal, Insert, Visual, Visual Line, Visual Block |
| `^` | Move to the first non-blank character | Normal, Visual, Visual Line |
| `_` | Move to the first non-blank character | Normal, Visual, Visual Line |
| `$` | Move to the end of the line | Normal, Visual, Visual Line |
| `End` | Move to the end of the line | Normal, Insert, Visual, Visual Line, Visual Block |
| `g_` | Move to the last non-blank character | Normal, Visual, Visual Line |
| `%` | Move to the matching bracket | Normal, Visual, Visual Line |
| `gg` | Move to the first line | Normal, Visual, Visual Line |
| `G` | Move to the last line, or to the count line | Normal, Visual, Visual Line |
| `Ctrl-D` | Move down one half page | Normal, Visual, Visual Line |
| `Ctrl-U` | Move up one half page | Normal, Visual, Visual Line |
| `Ctrl-F` | Move down one full page | Normal, Visual, Visual Line |
| `Ctrl-B` | Move up one full page | Normal, Visual, Visual Line |
| `zz` | Center the cursor line in the window | Normal, Visual, Visual Line |
| `zt` | Align the cursor line to the window top | Normal, Visual, Visual Line |
| `zb` | Align the cursor line to the window bottom | Normal, Visual, Visual Line |

A decimal count before a motion repeats it.

The arrow keys name the same four motions as `h`, `j`, `k`, and `l`. The two
word chords name the same motions as `w` and `b`. All six stay available in
Insert mode, where a letter is buffer text, so the user never leaves Insert mode
to move the cursor. Insert mode holds no count, so a digit before an arrow stays
buffer text there. A vertical arrow keeps the preferred display column, exactly
as `j` and `k` do.

Four keys reach the two ends of a line, and two pairs of them name the same
target. `0` and `Home` reach the first column. `^` and `_` reach the first
non-blank character. `$` and `End` reach the last column, and `g_` reaches the
last non-blank character. `$` and `g_` therefore differ only on a line that ends
with blanks. On a line of blanks alone, `^` keeps the last column and `g_` keeps
the first one, as the reference Vim does. `Home` and `End` stay available in
Insert mode, next to the arrow keys.

`%` reads the line of the cursor forward for the first `(`, `)`, `[`, `]`, `{`,
or `}`. It then moves to the partner of that bracket. The pair table of the text
objects names these three pairs, so one table serves both the jump and the
objects. The angle brackets stay out of it, because `<` and `>` are comparison
operators in most languages. The walk counts the nested pairs of the same
delimiter and crosses lines to the buffer ends. Two cases reach no partner and
report no match. One is a line that holds no bracket at or after the cursor. The
other is a bracket without a partner in the buffer. The cursor then stays where
it stands.

`%` matches by text alone. kvim holds no comment region and no string region at
the cursor. So a bracket inside a comment or a string literal matches like every
other bracket. A count repeats the jump, as it does for every other motion,
instead of naming a percentage of the file.

An operator takes `g_` and `%` as a characterwise, inclusive target. `dg_`
therefore deletes to the last non-blank character. `d%` deletes both brackets of
the pair and the text between them.

An operator reads `w` by two rules that the plain motion does not follow.

1. The last step of the count stops at a line end. `dw` on the last word of a
   line therefore removes that word and keeps the line. `d2w` across one line
   end removes both words and the line break.
2. `cw` on a non-blank changes to a word end, so the blanks after the word stay.
   On the last character of a word, that character ends the first word. `cw` on
   a blank follows rule 1.

The plain `w` motion keeps its own rule. So `w` on the last word of a line still
moves to the last character of that line.

### Operator Ranges

An operator range follows these rules of the reference Vim.

- An inclusive motion takes the complete grapheme cluster at its end. On an
  empty line it takes nothing, so `D` and `C` there never join lines.
- An exclusive motion that ends at the first column of a later line stops at the
  end of the previous line. It takes whole lines when it also starts inside the
  indent.
- A delete over several lines that leaves only blanks around it removes the
  whole lines. A change and a yank keep the character range.
- `l` under an operator takes the last character of a line.
- A Visual selection takes the line break of an empty line. No operator removes
  the final line break of the buffer.
- These abort the operator: `j` and the down arrow on the last line, and `k` and
  the up arrow on the first line. `b` at the start of the buffer aborts it too.
  A count for `dd`, `cc`, `yy`, `D`, `C`, `$`, or `g_` also aborts on the last
  line.
- An empty range writes no register and no clipboard. A delete or a change of an
  empty buffer writes none either.

macOS sends the `Option` chord as the `Alt` modifier, so `Option-Left` and
`Option-Right` arrive as `Alt-Left` and `Alt-Right`. The `terminal` module folds
six `Alt` encodings onto another chord while it normalizes the key. So the
registry holds one entry for each target chord. It needs no separate `Alt`
binding. Several terminals and terminal multiplexers send `Ctrl-Alt-H`,
`Ctrl-Alt-J`, `Ctrl-Alt-K`, and `Ctrl-Alt-L` as an `Alt` chord over a control
byte. They may also send `Alt-Backspace` and `Alt-Enter`. The module folds those
encodings as well. The table below names the reported code that carries the
`Alt` modifier and the chord it folds onto:

| Reported code | Folded key |
|---|---|
| `Left` | `Ctrl-Left` |
| `Right` | `Ctrl-Right` |
| `Backspace` or the control byte `\u{8}` | `Ctrl-Alt-H` |
| `Enter` or the control byte `\n` | `Ctrl-Alt-J` |
| The control byte `\u{b}` | `Ctrl-Alt-K` |
| The control byte `\u{c}` | `Ctrl-Alt-L` |

The enhanced keyboard reporting flags keep a modified arrow distinct from a
plain arrow.

A key that carries a modifier which no binding uses is rejected. The `terminal`
module never removes the modifier, so a modified key never reaches the binding of
the unmodified key. `Super`, `Hyper`, and `Meta` are always rejections.

`Alt` without `Ctrl` and without one of the folds above is `Esc` and then the
key, as in Neovim. A terminal sends such a chord as the `Esc` byte before the
key. The same bytes arrive when the user types `Esc` and a key and one read
returns both, for example over a slow connection. No binding uses `Alt` alone,
so the second reading loses nothing. `Shift` is part of the
character value, and `Shift-Tab` and `Shift-Enter` each arrive as their own code,
so all three keep their binding. Every other `Shift` combination is a rejection.

The key model carries no `Shift` chord. A shifted key that a terminal reports
distinctly is therefore one `KeyCode` of its own. The registry holds one entry
for it beside the unmodified key. `Shift-Enter` never answers for `Enter`, and
`Enter` never answers for `Shift-Enter`. A terminal reports `Shift-Enter` only
under enhanced keyboard reporting. A terminal without that capability, and a
multiplexer that hides it, report plain `Enter` instead, so the plain key keeps
its own meaning everywhere. A `Ctrl` or `Alt` chord over `Shift-Enter` names no
binding and stays a rejection, which keeps `Alt-Shift-Enter` away from the
`Alt-Enter` fold above.

No binding profile of kvim binds `Shift-Enter`. An embedding host binds it
through its own binding model. See [`embedding.md`](embedding.md).

### Operators, Registers, And Repeat

| Keys | Command | Modes |
|---|---|---|
| `d` | Delete over a motion | Normal |
| `c` | Change over a motion | Normal |
| `y` | Yank over a motion | Normal |
| `d` | Delete the selection | Visual, Visual Line, Visual Block |
| `c` | Change the selection | Visual, Visual Line, Visual Block |
| `y` | Yank the selection | Visual, Visual Line, Visual Block |
| `I` | Insert before every selected line, at the block left edge | Visual Block |
| `A` | Insert after every selected line, at the block right edge | Visual Block |
| `dd` | Delete the current line | Normal |
| `cc` | Change the current line | Normal |
| `yy` | Yank the current line | Normal |
| `D` | Delete to the end of the line | Normal |
| `C` | Change to the end of the line | Normal |
| `Y` | Yank to the end of the line | Normal |
| `Y` | Yank the selected lines | Visual, Visual Line |
| `Y` | Yank the block | Visual Block |
| `p` | Paste after the cursor | Normal, Visual, Visual Line, Visual Block |
| `P` | Paste before the cursor | Normal, Visual, Visual Line, Visual Block |
| `u` | Undo one step | Normal |
| `Ctrl-R` | Redo one step | Normal |
| `.` | Repeat the last change | Normal |

A waiting operator takes one target: a motion, a text object, or an operator
command. The repeated operator key means linewise, and another operator key
aborts both. Every other command interrupts the operator: the operator and its
register are dropped, and the command then runs. This rule serves a host command
such as a save. A key with no binding in the operator-pending table aborts the
operator and runs nothing. So `dx` changes nothing, and the next key acts in
Normal mode. The four arrow keys are motions there, so `d` with `Down` deletes
as `dj` does. `Ctrl-Left` and `Ctrl-Right` abort. `Ctrl-D`, `Ctrl-U`, `Ctrl-F`,
and `Ctrl-B` are no motions after an operator. The operator takes the key and
aborts. So the cursor and the view stay, as in the reference Vim. In the Visual
modes they extend the selection. A host command reaches a waiting operator
exactly as a key does.

Visual paste replaces the selection and preserves the source register.

A paste over a Visual block removes the block and puts the value at its left
column, as in Neovim.

- A block value replaces the rows one by one. Its further rows continue below
  the selection, and kvim adds lines past the end of the buffer. A shorter row
  of the value gains spaces when text follows it.
- A value of one line goes into every row that reaches the left column.
- A value of several lines goes into the first row only.
- A linewise value goes before the first selected line.

A register holds at most `COPIED_TEXT_BYTES_MAX` bytes of
[`clipboard.md`](clipboard.md#bounds). A paste, a delete, a change, or a yank
whose result would pass it changes nothing and reports the buffer size limit.

`.` runs the last change again. That covers the command or the operator with its
motion or text object, the count, the register, and the input of its Insert
session. A count on `.` replaces the earlier count. After a Visual operator, `.`
uses a range of the same size from the cursor, and a count does not change that
size. `.` does not repeat a Visual paste, a yank, or a move of the selection.
The change stays available after a buffer switch.

`"` names the register of the next operation, and the character after it is the
name. `"ayy` yanks the line into the register `a`, and `"ap` pastes it. `"`
names the unnamed register. `_` discards every write. An upper-case name appends
to its lower-case register. [`clipboard.md`](clipboard.md) records which
registers the system clipboard sees.

### The Leader Key

The leader belongs to the leader in every scope that binds keys of its own. The
file-tree sidebar therefore passes `Space` through to the leader instead of
acting on the selected row. Every leader sequence reaches its command from the
sidebar exactly as it does from a buffer. `l` and `h` open and close an entry,
`Enter` opens it, and `Tab` toggles it, so the sidebar needs no leader key of
its own.

A command that the sidebar does not own falls through to the owner that the
session picks next. A modal surface that reads its own answer, such as the
picker, takes every key while it stays open and passes no leader sequence.

### Binding Profiles

`kvim_input::BindingProfile` publishes the bounded semantic manifest that a
host consumes instead of parsing the standalone table. Each entry carries the
command identity, scope, validated sequence, group, description, text fallback,
unbound behavior, and static-prefix interruption policy. That policy reports
resolver arbitration. `WorktreeBindingMode::HostResolved` now publishes the
embedded manifest and current binding context through `kvim-embed`. The host
submits an instance- and generation-bound `WorktreeSemanticDispatch` after
physical arbitration. A completed resolver command is accepted only when the
active focus scope or picker overlay binds it. Direct `WorktreeEditor::command`
remains a semantic API and does not claim a physical binding.

The standalone profile preserves the first-release table. The embedded profile
leaves `Tab` and `Shift-Tab` unclaimed in Normal, Visual, and sidebar scopes,
while Insert and prompt scopes retain indentation and completion. It adds `]j`
and `[j` for forward and backward jumps, and `]a` and `[a` for the source annotations that only a host installs.
Bounded semantic overrides disable every physical binding of one command,
explicitly restore its first-release bindings, or replace all of its profile
bindings with validated mappings. An override set rejects conflicting enable,
disable, and replacement declarations for one command. It also rejects
duplicate sequences, oversized sequences, and prefix pairs before dispatch.

Merged host-global and focused-surface leader resolution uses
`WorktreeBindingModel`, the generic registry, and the shared resolver.
Host-global bindings receive first refusal. The implemented worktree facade
requires an addressed cancel-pending proposal and validated idle resume before
a host focus change.
It clears counts, operators, registers, text objects, and prompts atomically.
Static pending prefixes remain host-resolver state and do not create kvim
semantic state. `Tab` and `Shift-Tab` remain editor-owned in Insert mode and
internal prompts. Embedded Normal, Visual, and sidebar contexts leave these
keys available for host tab navigation. The implemented secondary semantic
bindings are `]j`, `[j`, `]s`, and `[s`.

### Text Objects

A text object names a range around the cursor without moving it first. An
operator takes it as its target, and a Visual mode takes it as its selection.

| Keys | Command | Scopes |
|---|---|---|
| `iw` | Select the word | Operator Pending, Visual, Visual Line, Visual Block |
| `aw` | Select the word and its blanks | Operator Pending, Visual, Visual Line, Visual Block |
| `iW` | Select the non-blank run | Operator Pending, Visual, Visual Line, Visual Block |
| `aW` | Select the non-blank run and its blanks | Operator Pending, Visual, Visual Line, Visual Block |
| `i(`, `i)` | Select inside the round brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `a(`, `a)` | Select the round brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `i[`, `i]` | Select inside the square brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `a[`, `a]` | Select the square brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `i{`, `i}` | Select inside the curly brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `a{`, `a}` | Select the curly brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `i<`, `i>` | Select inside the angle brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `a<`, `a>` | Select the angle brackets | Operator Pending, Visual, Visual Line, Visual Block |
| `i"` | Select inside the double quotes | Operator Pending, Visual, Visual Line, Visual Block |
| `a"` | Select the double quotes | Operator Pending, Visual, Visual Line, Visual Block |
| `i'` | Select inside the single quotes | Operator Pending, Visual, Visual Line, Visual Block |
| `a'` | Select the single quotes | Operator Pending, Visual, Visual Line, Visual Block |
| ``i` `` | Select inside the backticks | Operator Pending, Visual, Visual Line, Visual Block |
| ``a` `` | Select the backticks | Operator Pending, Visual, Visual Line, Visual Block |

The open and the close delimiter name one object, so `vi(` and `vi)` select the
same text. `i` takes the text between the delimiters, and `a` takes the
delimiters too.

A bracket pair nests, so a count names the pair that holds the previous pair, and
the scan crosses lines inside the buffer. A quote pair never nests: the quotes of
the cursor line pair from its first column, and a count above one names nothing.
A word object stays inside the cursor line, because a line break separates two
runs. `aw` takes the blanks behind the word, or the blanks before it when none
follow.

An empty inner object, such as `i(` on `()`, removes nothing. `c` enters Insert
mode inside the pair. Visual mode keeps its selection, except on an empty quoted
text, where it selects the two quotes.

A pair that does not close, a count without an outer pair, and a line without a
quote pair all leave the buffer unchanged. Every accepted object applies one edit
transaction, so one undo reverses it and `.` replays it.

### Search

| Keys | Command | Modes |
|---|---|---|
| `/` | Open the search prompt | Normal |
| `n` | Move to the next match | Normal |
| `N` | Move to the previous match | Normal |
| `Esc` | End the active search | Normal |
| `Ctrl-C` | End the active search | Normal |

Search compares the case by default. See [`settings.md`](settings.md). Ending the
search removes the match highlight. Both end keys reach the file-tree search as
well.

### Visual Selection

| Keys | Command | Modes |
|---|---|---|
| `J` | Move the selection down one line and keep it | Visual, Visual Line, Visual Block |
| `K` | Move the selection up one line and keep it | Visual, Visual Line, Visual Block |
| `<` | Shift the selection left one shift width and keep it | Visual, Visual Line, Visual Block |
| `>` | Shift the selection right one shift width and keep it | Visual, Visual Line, Visual Block |

A block operator applies to each selected line inside the block columns. A line
that is shorter than the block left edge receives no change. After `$`, the
block reaches the end of every line.

`I`, `A`, and `c` on a block type into the first line only. `Esc` writes the
text that the first line gained into every other line, and one undo reverses the
whole block. `I` and `c` skip a line that ends before the block. `A` pads that
line with blanks. No other line changes when the input leaves the first line or
adds a line break. A cursor move before the first input moves the insert column,
as in the reference Neovim.

### Files And Buffers

| Keys | Command | Modes |
|---|---|---|
| `Ctrl-S` | Save the active buffer | Every mode |
| `Space ww` | Save the active buffer | Normal |
| `Space wa` | Save every modified buffer | Normal |
| `Space wq` | Save the active buffer, then close the focused window | Normal |
| `Ctrl-E` | Reveal the active file in the file tree | Normal |
| `Ctrl-E` | Close the file tree | File Tree |
| `Space o` | Open the buffer picker | Normal |
| `Space fb` | Open the buffer picker | Normal |
| `Space q` | Close the focused window | Normal |
| `Ctrl-Q` | Close the focused window | Every mode |
| `Space x` | Unload the active buffer | Normal |
| `Space ff` | Open the file search picker | Normal |
| `Space f/` | Open the ripgrep search picker | Normal |

`Ctrl-S` saves without forcing an unrelated mode transition.

`Space w` opens the write group of the reference configuration, so no command
takes that prefix alone. `Space ww` writes the active buffer and reaches the
same path as `Ctrl-S`, formatter included. `Space wa` writes every modified
file-backed buffer instead. The editor runs one file operation at a time. So
that command writes the buffers one after another. It reports one result for the
complete run. A failed write stops the run. `Space wa` runs no formatter,
because a format question names the active buffer alone. `Space wq` writes the
active buffer and closes the focused window after a current write succeeds, as
`:wq` does. A failed or stale write closes nothing.

`Space q` and `Ctrl-Q` close the focused window, exactly as `:q` does. The
buffer stays loaded, so another window that shows it keeps showing it. The
close of the last window ends the editor. That close refuses while any open
buffer holds unsaved changes (D-003). `Ctrl-Q` keeps Insert mode and ends a
selection. `Space x` unloads the active buffer instead, as `:bd` does.
The unload closes the other windows that show the buffer. The focused window
shows the previously used buffer. The unload refuses a buffer that holds unsaved changes. After the last loaded buffer, it opens the scratch buffer and keeps the
editor open. See [`files.md`](files.md).

In the file-tree sidebar, `Space q` and `Ctrl-Q` hide the sidebar. They do not
close an editor window. The sidebar also keeps `q` and `Ctrl-E` for the same
close.

`Ctrl-E` opens the sidebar, expands every parent of the active file, and selects
that file. It moves the focus into the sidebar, so the tree keys act at once.
The sidebar then owns `Ctrl-E`, which closes the sidebar and returns the focus
to the editor window. One key therefore opens and closes the tree, as the
reference configuration does. A buffer without a file name opens the sidebar on
the workspace root and reports that it has no path to reveal.

### File Tree

These keys act while the file-tree sidebar holds the focus. They follow the
reference Neo-tree subset, and the navigation keys follow the buffer instead, so
one row list moves like another. The arrow keys therefore name the same four
keys as `h`, `j`, `k`, and `l`, exactly as they do in a buffer window. See
[`files.md`](files.md) for the behavior behind them.

| Keys | Command |
|---|---|
| `j` | Select the next entry |
| `k` | Select the previous entry |
| `Ctrl-D` | Select half a page down |
| `Ctrl-U` | Select half a page up |
| `Ctrl-F` | Select one page down |
| `Ctrl-B` | Select one page up |
| `gg` | Select the first entry, or the entry of the count |
| `G` | Select the last entry, or the entry of the count |
| `l` | Expand the selected directory, or open the selected file |
| `h` | Collapse the selected directory, or select the parent directory |
| `Down/Up/Right/Left` | The same four keys as `j`, `k`, `l`, and `h` |
| `Backspace` | Select the parent directory |
| `Enter` | Open the selected file, or expand the selected directory |
| `Tab` | Expand or collapse the selected directory |
| `R` | Read the workspace directories again |
| `a` | Add one file, one directory, or both |
| `d` | Delete the selected entry, after a confirmation |
| `r` | Rename the selected entry |
| `y` | Copy the selected entry |
| `x` | Cut the selected entry |
| `p` | Paste the held entries |
| `H` | Show or hide the hidden entries |
| `/` | Search the visible entries |
| `n` | Select the next match |
| `N` | Select the previous match |
| `Esc` | End the active search and release the held entries |
| `Ctrl-C` | End the active search and release the held entries |
| `q` | Close the file tree |
| `Ctrl-E` | Close the file tree |
| `Ctrl-Q` | Close the file tree |
| `Ctrl-H/J/K/L` | Focus the window in that direction |
| `Ctrl-Alt-H/J/K/L` | Move the inner border of the file tree in that direction |
| `Ctrl-S` | Save the active buffer |

Every navigation key accepts a count, and every move stops at the first and the
last row, so no move wraps. A count before `gg` or `G` names one row instead of
a number of steps, as it names one line in a buffer. The half-page and the
full-page moves read their size from the visible rows of the sidebar. The
selected row keeps the same scroll margin that a buffer window keeps.

`a`, `r`, and `/` read one line through the prompt of the message line, not
through a second input mechanism. The prompt returns the keys to the sidebar
when it closes. `Esc` and `Ctrl-C` cancel the prompt.

`a` reads one path, not only one name. `bla.txt` creates one file. `bla/`
creates one directory. `bla/bla.txt` creates the directory `bla` and the file
`bla.txt` inside it. The preset therefore binds no second add key, and `A` is
free for a host to bind. The `tree-add-directory` command still opens its own
prompt for a host that binds it. See [`files.md`](files.md).

`d` destroys data, so it asks before it deletes. The question names the entry,
and it names the count of several entries. The answer `y` performs the removal,
and every other answer leaves every entry in place. The answer returns the keys
to the sidebar. See the Confirmation section above and [`files.md`](files.md).

`r` and `p` destroy data only when the destination holds an entry already, so
they ask only then. The question names the destination, and it names the count
of several destinations. The answer `y` replaces them, and every other answer
leaves every source and every destination in place. A rename onto a free path
and a paste into a free name ask nothing.

The tree search keeps every row. It marks each matching name, and `n` and `N`
move the selection between the marks. The search opens a closed directory that
holds a match, and the end of the search closes exactly those directories
again. See [`files.md`](files.md).

`Esc` and `Ctrl-C` cancel the sidebar work of the user. They end the active
search. They release the entries that `y` or `x` holds. So one key drops a paste
that the user no longer wants. [`files.md`](files.md) owns the rule of the
file-operation clipboard.

`a` and `p` act on the destination directory, which is the selected directory,
or the directory of the selected file. `Enter` on a file opens it in the editor
window that held the focus, and the focus follows the file.

`Tab` toggles the selected directory, so one key answers both directions. `l`,
`h`, and `Enter` keep their own meanings beside it. The embedded binding profile
strips this binding, because it reserves `Tab` and `Shift-Tab` in the sidebar
for the tab navigation of a host. `Shift-Tab` stays unbound in the sidebar.

`l` and `h` follow the nvim-tree and neo-tree rule. `l` only ever moves deeper.
It opens a closed directory. It keeps an open directory open. It opens a file in
the editor window, as `Enter` does. `h` closes an open directory. On a file, and
on a closed directory, it selects the directory that holds the entry instead.
Two presses therefore take a file to its folder and then close that folder. The
workspace root holds no row, so `h` at the top level changes nothing.

### Pickers

These keys act while one picker is open. They follow the reference Telescope
subset. See [`files.md`](files.md) for the behavior behind them.

| Keys | Command |
|---|---|
| `Down` or `Ctrl-J` | Select the next result |
| `Up` or `Ctrl-K` | Select the previous result |
| `Ctrl-D` | Select half a result page down |
| `Ctrl-U` | Select half a result page up |
| `Enter` | Open the selected result |
| `Esc` | Close the picker |
| `Ctrl-C` | Close the picker |
| `Backspace` | Remove the character before the query cursor |
| `Ctrl-W` | Remove the word before the query cursor |
| Every motion key of the prompt line | Move the query cursor |

An accepted row gives the keys to the editor window, also when the picker opened
from the file-tree sidebar. The sidebar stays open.

Every other printable key extends the query. The picker reads its query through
the prompt line. So the query takes every motion of that line, and the query row
draws the cursor of it. `Backspace` on the empty query closes the picker, as it
does for every other prompt. `Ctrl-W` on the empty query changes nothing. Unlike
`Backspace`, it never closes the picker. A host that binds `Ctrl-W` elsewhere
must not close a picker with it. Both keys work the same way on the command
line, the search prompt, the file-tree prompt, and the confirmation. A closed
picker restores the previous view exactly, because the picker changes no editor
state until the reader accepts one row.

`Esc` and `Ctrl-C` close the picker through the prompt that holds its query, so
the picker table binds neither key. The cancel of the prompt clears the query
and the picker together.

`Ctrl-D` and `Ctrl-U` move the selection by half the visible result rows, beside
the `Ctrl-J` and `Ctrl-K` that move it by one row. The picker reads no buffer,
so these two keys name two picker commands and not the half-page motions of a
window. A step stops at the first and at the last result and never leaves the
list. An empty list ignores both keys. The preview follows the new selection
exactly as a one-row move does.

### Windows

| Keys | Command | Modes |
|---|---|---|
| `Ctrl-H` | Focus the window to the left | Normal |
| `Ctrl-J` | Focus the window below | Normal |
| `Ctrl-K` | Focus the window above | Normal |
| `Ctrl-L` | Focus the window to the right | Normal |
| `Ctrl-Alt-H` | Resize the window six cells to the left | Normal |
| `Ctrl-Alt-J` | Resize the window six cells downward | Normal |
| `Ctrl-Alt-K` | Resize the window six cells upward | Normal |
| `Ctrl-Alt-L` | Resize the window six cells to the right | Normal |
| `Space Enter` | Split the window with the adaptive rule | Normal |
| `Ctrl-Enter` | Split the window with the adaptive rule | Normal |
| `Space \` | Split the window with the inverse adaptive rule | Normal |
| `Ctrl-\` | Split the window with the inverse adaptive rule | Normal |

`Space q` and `Ctrl-Q` close the focused window. `:q` and `:q!` reach the same
path, and the close of the last window protects unsaved changes (D-003, D-008).
See the Files And Buffers section above for the key that unloads a buffer.

The terminal requests enhanced keyboard reporting so `Ctrl-Alt`, `Ctrl-Enter`,
and `Ctrl-\` chords stay distinct. A terminal that cannot report one chord leaves
the leader form usable. See [`windows.md`](windows.md) for the resize model and
the adaptive split rule.

### Language Services

| Keys | Command | Modes |
|---|---|---|
| `Space /` | Toggle the comment on the current line | Normal |
| `Space /` | Toggle the comment on the selected lines | Visual, Visual Line |
| `gd` | Go to the definition | Normal |
| `Space k` | Show hover information | Normal |
| `Space e` | Show the diagnostic float | Normal |
| `]d` | Move to the next diagnostic | Normal |
| `[d` | Move to the previous diagnostic | Normal |
| `Space cf` | Toggle format-on-save for the active buffer | Normal |

See [`language-services.md`](language-services.md) for the behavior behind these
commands.

### Language Floats

These keys act while one language float holds more rows than it shows. They move
the float as they move a window in Neovim.

| Keys | Command |
|---|---|
| `Ctrl-E` | Scroll the float one row down |
| `Ctrl-Y` | Scroll the float one row up |
| `Ctrl-D` | Scroll the float half of its shown rows down |
| `Ctrl-U` | Scroll the float half of its shown rows up |
| `Ctrl-F` | Scroll the float its shown rows down |
| `Ctrl-B` | Scroll the float its shown rows up |

Every other key closes the float and keeps its usual action. A float that shows
all of its rows keeps no scroll key, so these keys close it and act as usual.

[`changes.md`](changes.md#navigation) names the keys of the change marks and of follow
mode (D-045). They join the tables of this document with their actions.

### Changes

| Keys | Command | Modes |
|---|---|---|
| `]c` | Move to the next change: `next-change` | Normal |
| `[c` | Move to the previous change: `previous-change` | Normal |
| `Space gp` | Show the previous text of the change under the cursor: `show-change` | Normal |
| `Space gu` | Bring back the previous text of the change under the cursor: `restore-change` | Normal |
| `Space gx` | Mark every incoming change of the buffer as seen: `mark-changes-seen` | Normal |
| `Space gc` | Open the change list: `open-change-list` | Normal |
| `Space gf` | Turn follow on or off for the focused window, or resume it: `toggle-follow` | Normal |

`]c` and `[c` visit the incoming changes while the buffer holds one, and the commit
changes otherwise. The cursor lands on the first non-blank character of the first line
of the change, and the visit marks the change as seen. A count steps over several
changes. Neither key wraps, and a step past the last or the first change reports that
fact. The report names the next or the previous file of the change list. A second key
at the same place opens that file at its first change. Like `]d` and `[d`, the steps
inside a buffer record no jump. The step into another file records one. The which-key overlay lists
`Space g` as one group. See [`changes.md`](changes.md#navigation).

`Space gu` replaces the lines of the change under the cursor with its previous text, as one
undo step. A conflict takes the lines of the file. A change without a previous text changes
nothing and says so. A file that the commit does not hold has none. Commit marks of an older
text wait for the next comparison.

`Space gc` opens a picker of the files with incoming changes, newest first. The files
that the Git status names as changed follow in path order. A row shows the mark of
the file tree and the source label. The preview and the accepted row place the file at
its first change. A file that no buffer holds enters the list by its path alone, so it
opens at its first line.

`Space gf` makes the focused window the follow window, and a second press ends follow.
The follow window moves to the newest incoming change, and no other window moves.
While it holds the focus, the move waits for Normal mode, no pending key, and no open
question, prompt, or picker. A move or an edit of the user in it pauses follow, and
`Space gf` resumes it at the newest change. A file that follow opened is a preview
buffer, and the next opened file replaces it until the user touches it. The winbar
shows `follow` or `follow paused` and the count of incoming changes. See
[`changes.md`](changes.md#the-follow-window).

### Source Presentation

| Keys | Command | Modes | Profile |
|---|---|---|---|
| `]a` | Move to the next source annotation | Normal | Embedded |
| `[a` | Move to the previous source annotation | Normal | Embedded |

Only an embedding host installs a source presentation, so only the embedded
profile binds these two keys. The standalone profile leaves `]a` and `[a`
unclaimed, because no standalone editor holds an annotation to move between.
Neither key wraps. The first annotation refuses a previous step and the last
annotation refuses a next step. A step reveals its annotation through the
placement rule of [`windows.md`](windows.md). The diagnostic motions stay
separate and stay in both profiles, because a diagnostic comes from a language
server and an annotation comes from the host.

`Ctrl-]` carries no kvim binding in any scope. An embedding host reserves it as
the escape that leaves the editor.

### Jump List

| Keys | Command | Modes |
|---|---|---|
| `Ctrl-O` | Jump back to the previous position | Normal |
| `Tab` | Jump forward to the next position | Normal |

A terminal reports `Ctrl-I` as `Tab`, which is why `Tab` carries the forward
step. `Tab` keeps its own commands in Insert mode and on the prompt line. See
[`windows.md`](windows.md) for the jump list that these two commands walk.

A jump records the position that the cursor held before it moved. These sources
record one jump: a definition jump (`gd`), an accepted picker row, and an opened
file-tree entry. `:<number>`, an accepted search query, `n`, `N`, `gg`, `G`, and
`%` record one too. The picker row can come from the file picker, the ripgrep
picker, or the buffer picker. Every other motion records nothing. The half-page
and the full-page moves record nothing. A jump motion that serves as the target
of a waiting operator records nothing either, because the motion serves one
change. The diagnostic motions, `]d` and `[d`, record nothing as well. The
source-annotation motions, `]a` and `[a`, record nothing either.
