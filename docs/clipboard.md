# Clipboard

## Ownership

The `clipboard` module owns the system clipboard boundary. It runs the platform
clipboard command through the bounded process service. It holds no register
value.

The `editor` module owns the registers. A register value stays inside the editor
even when the clipboard command fails. See [`responsiveness.md`](responsiveness.md)
for the process bounds and the deadline rule.

## The Provider Boundary

The clipboard is an input and output boundary. One trait declares the two
operations, read and write. Each platform supplies its own implementation behind
that trait.

The editor depends on the trait only. It never names a platform, a command, or a
selection. This keeps one rule: a new clipboard implementation needs no editor
change.

kvim supplies these implementations:

- one macOS implementation,
- one Linux implementation, which selects the Wayland or X11 commands,
- one implementation that performs no operation, for a system with no clipboard
  command,
- one memory implementation, for tests.

The composition root selects the implementation once, at startup, and injects
it. The platform branch stays inside the `clipboard` module. The editor and the
register logic contain no platform condition.

## The Host Grants The Access

A host names the clipboard policy, never the implementation. `ClipboardAccess`
holds the two policies:

- `ClipboardAccess::None` reaches no clipboard command at all. Every yank and
  every put stays inside the registers of that editor. This is the default, so
  no test and no host reaches the platform clipboard by accident.
- `ClipboardAccess::System` reaches the clipboard command of this platform.

`WorktreeEditorBuilder::capabilities` accepts the
policy. The selection runs once, inside that call, because it reads the target
platform and the executable search path. The `SessionClipboard` value stays
private, so no host names a clipboard command, a selection, or an executor.

The standalone `kvim` binary grants `ClipboardAccess::System`, which keeps the
behavior that the editor always had. An embedded editor keeps the default until
its host grants more.

`Session` keeps the granted policy in one `clipboard_access` field, and
`Session::clipboard_access` returns it. The field is not a second copy of a
readable fact: `SessionClipboard` holds a boxed platform boundary and can report
no policy, so this field is the only record of what the host granted. The
accessor mirrors `Session::access` for the editor access policy, so a host reads
back both grants through the same shape. Both stay.

A later implementation, for example an OSC 52 clipboard for a remote terminal,
joins the same trait and needs no change outside this module.

## The Unnamed Register

The unnamed register mirrors the system clipboard. The reference Neovim
configuration sets `clipboard=unnamedplus`, so a yank reaches other applications
and an external copy reaches the editor.

A yank, a delete, and a change write the unnamed register and then write the
system clipboard. A paste reads the system clipboard.

## The Named Registers

An operation that names a register with `"` reads and writes that register
alone. The system clipboard never sees a named register, so `"ayy` reaches no
other application and no external copy replaces the stored value.

The `editor` module holds the named registers beside the unnamed one, and its
revision counts the unnamed writes alone. The mirror reads that revision, so a
named write starts no clipboard work. A paste that names a register reads it
directly and starts no clipboard read either, so it changes the buffer on the
first step.

`"` names the unnamed register, so `""yy` behaves exactly like `yy` and still
reaches the system clipboard. `_` is the black-hole register: a write to it
discards the value, and a read from it holds nothing. An upper-case name appends
to its lower-case register, which is the rule that Vim follows.

## The Event Loop

The terminal event loop must never wait for a clipboard command. See
[`responsiveness.md`](responsiveness.md). Every clipboard operation therefore
runs in two steps.

1. The session runs the operation. An implementation that needs no external
   command finishes at once. An implementation that needs one produces a command
   instead of a value.
2. The event loop hands that command to the bounded process service. The output
   returns to the session, which repeats the same operation over that output and
   finishes it.

A yank finishes on the first step from the view of the user, because the unnamed
register already holds the value. A paste waits for the second step, because it
needs the clipboard text. A paste that waits changes nothing, so the buffer stays
exactly as it was until the read resolves.

A paste lands where its key was pressed (D-017). It takes the buffer, the window,
the cursor, the selection, and the mode of that moment, also when a background
answer shows another buffer in that window before the read resolves. A reload or
a format can change the text under a waiting paste. The paste then lands at the
cursor that the window holds now, and kvim drops it when the window left that
buffer. A paste that starts in the file sidebar changes no buffer.

A paste key that arrives while the startup file loads waits for that load, so it
pastes into the startup file (D-017). A host can queue its startup file while a
paste already waits. That paste lands in the scratch buffer, and kvim then keeps
that buffer.

## Held Input

Input that arrives while a paste waits is held in order and runs after the paste
(D-017). `pG` therefore gives the same result as in Neovim. A successful read, a
failed read, and an abandoned read each end the wait.
[`input-actions.md`](input-actions.md#held-input) owns the rule of held input,
which file operations use too.

## Who Owns The Clipboard Content

A system clipboard can hold an older text than the unnamed register: a write
takes time, and a write can fail. A paste must never take that older text. kvim
therefore keeps one fact about the content, after the model of the clipboard
provider of Neovim:

| State | Meaning | Paste |
|---|---|---|
| Foreign | kvim wrote nothing yet. | Reads the clipboard. |
| Unconfirmed | The newest write of kvim did not report success yet, or it never will. | Takes the unnamed register and reads nothing. |
| Written | The newest write reported success. Another program can have replaced the text since. | Reads the clipboard and compares. |

The `Clipboard` value of `kvim-clipboard` owns this state. No caller compares a
text or a time.

A yank, a delete, and a change make the content unconfirmed at once. A write that
succeeds makes it written. A write that fails, that passes its deadline, or that
the bound refuses leaves it unconfirmed until a later write succeeds. A copy of
another program therefore has no effect on a paste in that time.

The session runs one clipboard operation at a time, and one publication slot
holds it. A newer operation cancels the command of the operation that it
replaces and resolves that operation from internal state, so a waiting paste can
never wait for a result that no longer arrives. A paste that needs no read
replaces no operation, so a write that did not start yet still happens.

## Exit

The text of a yank reaches the clipboard also when the editor ends at once, as in
Neovim. The shutdown hands the waiting write command to the runtime before it
rejects new work, and it does not cancel a write command. The runtime waits for
that command within the deadline of the command.

A write command is a handover process. It keeps the text in a background process
after it ends, as `wl-copy`, `xclip`, and `xsel` do. kvim therefore reads no
output of a write command. Its exit status alone reports the outcome.

## Linewise Values Across The Boundary

A register value is characterwise, linewise, or blockwise. A system clipboard
carries text only. It carries no shape.

kvim keeps the shape with the written state. On a paste, kvim compares the
clipboard text with that value. Equal text means the clipboard still holds the
kvim value, so the paste uses the recorded shape. Different text means another
application wrote the clipboard, so the paste treats the text as
characterwise, unless the text ends with a line ending, which makes it linewise.

This rule keeps `yy` followed by `p` linewise, and it keeps an external copy
usable.

## Platform Commands

kvim selects the command at startup and records the selection. It never guesses
per operation.

| Platform | Write | Read |
|---|---|---|
| macOS | `pbcopy` | `pbpaste` |
| Linux, Wayland | `wl-copy` | `wl-paste --no-newline` |
| Linux, X11 | `xclip -selection clipboard` | `xclip -selection clipboard -o` |
| Linux, X11 fallback | `xsel --clipboard --input` | `xsel --clipboard --output` |

On Linux, kvim prefers the Wayland commands when the session is a Wayland
session. It falls back through the X11 commands in the order above. It selects
the first command that exists on `PATH`.

## Failure Behavior

A missing command, a failed command, a timeout, and a cancelled command are all
expected runtime states. None of them may lose editor data.

- A failed clipboard write keeps the internal register value. The yank succeeded.
  kvim reports the clipboard failure once and continues.
- A failed clipboard read falls back to the internal register value.
- kvim reports a missing clipboard command once for each session, not once for
  each operation.

kvim reports only a proven failure. Each failure states whether the transfer
provably did not happen, or whether kvim never learned the outcome.

| Outcome | Report |
|---|---|
| The command reported a non-zero status, or a signal ended it | kvim reports the failure |
| The command did not start | kvim reports the failure |
| The bounded process service refused the command | kvim reports the failure |
| The clipboard holds bytes that are not text | kvim reports the bytes |
| The text passes the copied text bound | kvim reports the bound |
| The command passed its deadline | kvim reports nothing |
| A newer operation cancelled the command | kvim reports nothing |

A command that kvim stopped waiting for proves no outcome, so kvim shows no
failure for it.

kvim keeps the register value on every one of these paths, and the next paste
takes it after a write without success, so a silent outcome loses nothing.

The editor stays fully usable without any clipboard command. A remote terminal
without a clipboard tool is a supported environment.

## Bounds

The clipboard command runs through the bounded process service of
[`responsiveness.md`](responsiveness.md).

- One transfer and one register value hold at most `COPIED_TEXT_BYTES_MAX`
  bytes: the text bound of a buffer and one CRLF line ending. A yank of a
  complete file therefore always fits (D-022). A compile-time check keeps this
  bound within the process input and output bounds. A longer clipboard text
  stays outside the editor, and the paste takes the unnamed register.
- A read has a deadline of 10 seconds (D-023). The wait follows the OSC 52
  provider of Neovim, `lua/vim/ui/clipboard/osc52.lua`, which waits 1 second
  and then 9 seconds.
- A write uses the process deadline default.
