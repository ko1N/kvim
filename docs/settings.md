# Settings

## Ownership

`kvim-settings` owns the standalone `EditorSettings` structure and every
standalone default in it. It depends on no other kvim crate. Only the crate
dependency table in [`architecture.md`](architecture.md) decides which other
crates may depend on it.

`EditorSettings` is the single owner of adjustable standalone editor behavior.
A standalone module reads such a value from the injected `EditorSettings`.
Public library limits and policies use validated feature-specific configuration
types. A syntax-only, LSP-only, keymap, UI, or embedded consumer does not need to
construct `EditorSettings`.

A fixed safety cap is not an adjustable value. Runtime, picker, syntax, and
protocol caps stay in their owning documents. Public request and instance limits
can be lower validated values inside those caps. See
[`responsiveness.md`](responsiveness.md), [`files.md`](files.md), and
[`language-services.md`](language-services.md).

The defaults match the Neovim behavior that [`neovim-parity.md`](neovim-parity.md)
records (D-007).

## Structure

`EditorSettings` contains one group for each subject below. A group is a typed
structure, not a flat list of primitives.

## Changes

| Field | Default |
|---|---|
| Commit marks | Enabled |
| Incoming highlights | Enabled |
| Follow opens files | Enabled |

[`changes.md`](changes.md#settings) owns the change marks and follow mode (D-045).
Commit marks off: no committed text is read, and the number column takes no change color.
Incoming highlights off: an outside change still applies, and its lines take no background.

## Display

| Field | Default |
|---|---|
| Line numbers | Enabled |
| Relative line numbers | Enabled |
| Vertical scroll margin | 2 rows |
| Horizontal scroll margin | 4 columns |
| Sign column | Always visible |
| Scrollbar | Enabled |

[`windows.md`](windows.md) owns the presentation behavior for these fields.

## Indent

| Field | Default |
|---|---|
| Expand tab to spaces | Enabled |
| Tab width | 4 columns (1 to 255) |
| Shift width | Follows the tab width |
| Indent width override | Follows the language |

A language adapter declares the width of one indent level for its language,
exactly as it declares its comment token. See
[`language-services.md`](language-services.md). `EditorSettings` resolves one
indent width for the active buffer, in this order:

1. The indent width override wins, when the user sets an explicit width.
2. Otherwise, the width that the language adapter declares wins.
3. Otherwise, the shift width applies, for a buffer that no adapter serves. The
   shift width follows the tab width by default, so the default resolution of
   such a buffer is the tab width.

The resolved width is one indent level. The automatic indent, the tab key, the
Visual `<` and `>` commands, and the formatting request of a language server
all step by it.

[`text-model.md`](text-model.md) owns the indent policy.

## Search

| Field | Default |
|---|---|
| Case sensitivity | Sensitive |
| Highlight matches | Enabled |

Case sensitivity is one mode with three values: sensitive, insensitive, and
smart case. Smart case ignores the case until the query contains an uppercase
character. One mode replaces the reference pair of ignore-case and smart-case
flags, because that pair can express a state that has no meaning. The default
compares the case, as `/` does in Neovim. The pickers match with their own
smart-case rule and do not read this field.

## Windows

| Field | Default |
|---|---|
| Horizontal split placement | Below |
| Vertical split placement | Right |
| Adaptive split ratio | 2.5 |
| Resize step | 6 cells |
| Minimum window width | 20 cells |
| Minimum window height | 3 rows |
| File tree width | 40 cells |
| File tree icons | Shown |

[`windows.md`](windows.md) owns the split, focus, and resize behavior. The file
tree width is the width of the right sidebar when it opens. A directional resize
toward the sidebar changes the width of the open sidebar, not this default.

The file tree icons setting is a mode with two values: shown and hidden. An icon
needs a patched font, and the reference configuration installs one, so the
default shows the icons. A terminal without a patched font hides them, and the
tree still aligns. The one setting turns every file icon off together. The file
tree, the which-key rows, and the picker result rows all read it. So no list
loses its alignment while another keeps its glyphs. [`files.md`](files.md) owns
the icon table.

## Files

[`large-files.md`](large-files.md#settings) owns the target settings for a file above the threshold (D-046).

| Field | Default |
|---|---|
| Persistent undo file | Enabled |
| Unsaved-edit recovery | Enabled |
| Maximum recovery record text | 20 MiB |
| Format on save | Enabled |
| Atomic save | Enabled |
| Large-file threshold (`files.large_file_bytes`) | 20 MiB |
| Large-file colors (`files.large_file_colors`) | Enabled |

The threshold and the maximum recovery record text remain raw in
`FileSettings` so settings overrides can replace them before realization.
`EditorSettings::realize` validates both values. Each value must be nonzero
and must not exceed `LARGE_FILE_BYTES`, which is 20 MiB. The recovery value
must not exceed the realized threshold. A file above the realized threshold
does not load as a whole file. The recovery setting applies only to file-backed `WorktreeEditor` buffers.
It has no effect on `MemoryEditor`.

The persistent undo file and recovery settings have an effect only when the
caller supplies a state directory.

[`files.md`](files.md) owns saving, conflicts, persistent undo files, and
unsaved-edit recovery. Format
on save is the default for each new buffer. The per-buffer toggle does not
change this default. The setting names no formatter: the language adapter
decides whether an external program or a language server formats the buffer.
See [`language-services.md`](language-services.md).

## Input

| Field | Default |
|---|---|
| Which-key delay | 500 ms |
| Count maximum | 999,999,999 |
| Pending keys maximum | 50 keys |

The pending keys maximum is the length of the longest key sequence that one
binding holds. Neovim accepts at most 50 keys in one mapping (`:help limits`),
and kvim uses the same value (D-022). `PENDING_KEYS_MAX` in `kvim-settings` and
`SEQUENCE_KEYS_MAX` in `kvim-keymap` hold this one value, and a constant
assertion in `kvim-input` keeps them equal.

A pending key sequence has no timeout, so this table holds none. The sequence
waits for the next key until `Esc`, `Ctrl-C`, a mismatch, a completed command, or
a mode change ends it.

[`input-actions.md`](input-actions.md) owns modes, commands, and sequence
resolution. The resolver never reads a clock. The event loop supplies elapsed
time and compares it with the which-key delay.

## Language

| Field | Default |
|---|---|
| Check depth | Lints |
| Diagnostics | Enabled |

The check depth is language neutral. It selects the compile check or the
extended lint check of a language. Each language adapter maps the mode onto the
option of its own server, so no setting names one server. The Rust adapter maps
the lint check onto `clippy` and the compile check onto `check`.

[`language-services.md`](language-services.md) owns the language adapter
boundary and the language server session.

Kvim language adapters translate `EditorSettings` into neutral syntax and LSP
declarations. The public `kvim-syntax` and `kvim-lsp` APIs do not accept
`EditorSettings` and do not name a standalone setting.

## Mouse

| Field | Default |
|---|---|
| Wheel scroll distance | 3 rows |
| Sidebar double-click interval | 500 ms |

`MouseSettings::scroll_rows` and `MouseSettings::double_click_interval` are raw
until `EditorSettings::realize` runs. Each value must be greater than zero.
Neither has a maximum, because Neovim accepts each value of `mousescroll` and
`mousetime` (D-022). The defaults are the Neovim defaults of these two options.
A scroll stops at the end of the buffer, so a large distance does no more work.

## Notifications

| Field | Default |
|---|---|
| Overlay rows | 16 rows |
| Spinner period | 1 s |
| Finished item lifetime | 2 s |

The notification overlay shows the work-done progress of every language server,
and nothing else. The row bound drops the oldest row above it. The spinner period is the time of one complete spinner cycle, and the
overlay divides it by the number of spinner frames. The lifetime is the time
that a finished item stays visible.

The defaults match the reference `fidget.nvim` configuration.
[`language-services.md`](language-services.md) owns the overlay, and
[`responsiveness.md`](responsiveness.md) owns the deadline that drives it.

## Theme

`EditorSettings` holds no color. The complete palette lives in
`crates/kvim-tui/src/theme.rs`, beside the semantic roles that use it, so a user
who recolors the editor edits one file and rebuilds.

This is a deliberate exception to the rule that every adjustable value belongs
to `EditorSettings`. A color is presentation data, not behavior, and splitting
the palette between two crates made the simple act of recoloring the editor
touch two files. The same reasoning places the icon table of the file tree in
`kvim-tui`. [`windows.md`](windows.md) owns the palette, the semantic roles, and
the instructions for recoloring.

## Typed Values

Each field carries its mode and its unit in the type system. A field is not a
bare primitive:

- A duration is a duration value, not a number of milliseconds.
- A width, a margin, and a resize step are cell counts, not plain integers.
- The adaptive split ratio is a validated positive ratio.
- The shift width is a mode with a variant that follows the tab width and a
  variant that holds an explicit width. This makes an inconsistent pair of
  widths unrepresentable.
- The sign column, the case sensitivity, the split placements, the file tree
  icons, and the check depth are modes, not boolean flags or strings.
- The mouse scroll distance is a row count. Realization validates its nonzero
  bounded raw value before editor state exists.
- The scrollbar is an unconstrained display toggle. It covers every editor pane
  and the file sidebar. It needs no numeric validation.

A constructor validates each value and establishes its invariant. Public fields
do not bypass this boundary. Realization rejects these values:

- zero resolver and window bounds
- a large-file threshold or a recovery limit outside its supported range
- a recovery limit above the large-file threshold
- malformed linewise values
- oversized registers and edited-line seeds
- runtime capacities above their published maximum

These checks run in release builds and return typed errors for invalid
consumer input. Debug assertions protect only invariants that a validated
boundary already established.

Rendering uses horizontal scrolling. The first release has no line-wrapping
setting because no wrapping architecture exists.

## Configuration Loading

The first release does not parse a configuration file. `EditorSettings` uses its
defaults for every field.

A later standalone release can add a loader that overrides these fields. The
loader parses, validates, and realizes user values. It then constructs the same
typed `EditorSettings` value. Every field in this document must stay overridable
by that loader. Do not add a value that only a loader could set. Do not add
standalone adjustable behavior outside `EditorSettings`.
