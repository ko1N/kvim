# Embedding

## Ownership

This document owns host, driver, embedded editor, event lifecycle, workspace
composition, external use, and public example rules.

Kvim supplies bounded library capabilities. A host composes them. Kvim knows no
host session, agent, tool, task, plan, or other host-domain concept.

## Facade Contract

`kvim-embed` is the only supported high-level editor facade. Its default
feature set publishes `MemoryEditor`. `WorktreeEditor` is an existing separate
rendered editor behind the `worktree` Cargo feature. `WorktreeEditor::has_modified_buffer`
reports whether any loaded buffer, active or inactive, has unsaved changes. The
query is a pure borrowed predicate over the bounded buffer collection. It
allocates nothing, performs no input or output, and publishes no path, text,
buffer identity, or private implementation value. Host-resolved input,
bounded binding publication, addressed cancellation, merged host registries,
independent presentation ownership, and semantic command/status/sidebar state
are available through production facade APIs.
`MemoryEditor` remains the default path.
`MemoryEditor` owns one bounded `TextBuffer`, one modal `EditingState`,
registers, one window, validated `EditorSettings`, and its accepted rectangle.
It applies caller-resolved
`Command` values, literal Insert-mode text, and host-owned elapsed time. Elapsed
time produces no transition because this editor has no timer-driven state. It
renders plain text, line numbers, and the cursor into a caller-supplied ratatui
buffer.

`MemoryEditor::open` validates the settings and the nonempty geometry before it
creates state. It holds a text of any size in memory, because the large-file
threshold applies to files alone. `MemoryEditor::resize` validates new geometry.
`MemoryEditor::render` validates that the complete accepted rectangle fits the
cell buffer before it changes a cell. Drop ends the pure in-memory lifecycle;
there is no explicit close operation because cleanup cannot fail.

The editor creates no worktree and has no service request type. Pointer values
live in `kvim-keymap`, below terminal conversion and both facade
implementations. Its default Cargo dependency closure contains no `kvim-tui`, `kvim-runtime`,
`kvim-language`, `kvim-lsp`, `kvim-workspace`, `kvim-path`, `kvim-terminal`,
Tokio, crossterm, notify, or cap-std. Terminal lifecycle remains host-owned.
`crates/kvim-embed/examples/in_memory_editor.rs` opens supplied text, edits it,
renders it, and drops the editor.

The facade has two rendered editor types. `MemoryEditor` edits supplied bounded
text and renders to a caller-supplied ratatui buffer. It requires no worktree,
filesystem, Git, watcher, process, or language service. `WorktreeEditor` is a
separate type behind the `worktree` Cargo feature. It adds explicit worktree
capabilities.
Do not add a common editor trait until shared behavior requires one.

The default `kvim-embed` feature set is in-memory only. It must not compile
`kvim-tui`, `kvim-runtime`, `kvim-language`, `kvim-lsp`, `kvim-workspace`,
`kvim-path`, `kvim-terminal`, Tokio, crossterm, notify, or cap-std. The
`worktree` feature enables the worktree path and forwards grammar features to
both `kvim-language` and `kvim-tui` only through that path.

The `worktree` constructor owns a private Tokio executor and isolated worker
and process capacity. `WorktreeCapacity::new(workers, processes)` rejects only a
zero count. The result queue has no capacity argument.

See the [migration notes](architecture.md#migration-notes) for the removed
capacity maxima.

Hosts call `dispatch`, await `ready`, pass the opaque
`WorktreeCompletion` to `apply`, and consume `shutdown`. `has_outstanding_work`
tells a host after `dispatch` whether `ready` still has a result to wait for.
A host or a test then waits for events and not for a quiet time. A timed-out shutdown
returns `WorktreeDrain`, which owns the executor until mandatory events arrive.
No public signature names Tokio, channels, runtime work payloads,
`EditorDriver`, `Session`, or runtime, language, and workspace package types.
Public asynchronous methods still require host polling. Their internal work
runs on the private executor.

Explicit consuming `shutdown` is required to observe mandatory durable-work
events. Drop cancels internal owners before it shuts down the executor. Drop is
a best-effort fallback and does not promise durable event delivery.

The facade reads no state directory and no home directory from the environment.
`WorktreeEditorBuilder::state_directory` sets the absolute directory of the
persistent undo files and the recovery records ([`files.md`](files.md)). Without
it, the editor has neither, and all other behavior is the same.
`WorktreeEditorBuilder::home_directory` sets the directory that the file-sidebar
header shortens to `~`.

The facade reads no environment variable either. A `$NAME` in a typed path
expands only through the lookup of `WorktreeEditorBuilder::variables`, and a `~`
only through `home_directory`. A path that a host passes in a call expands
nothing.

The facade assigns each `WorktreeEditor` an opaque `WorktreeInstanceId`.

One owner asks about crash-recovery records, so a user gets one question.
`WorktreePresentation::recovery_question` selects that owner (D-005, D-012).
With embedded ownership, which `standalone()` and the default select, kvim shows
its dialog and publishes no `RecoveryCandidate`. It publishes
`RecoveryDecided` for each answer. With host ownership, which
`integrated_host()` selects, kvim asks nothing and the host decides each
candidate, as the next paragraph describes. `:recover` then publishes each
listed candidate again.

`WorktreeEditor::question_awaits_frame` reports an open question of kvim that no
frame showed yet: a recovery question or a confirmation. A key that the host
passes to the editor in that time decides nothing. A host therefore renders after
each update. A host that holds waiting input passes it first and renders after
that.

Recovery uses a facade-owned `WorktreeRecoveryId` for each undecided record of a
file-backed buffer. `WorktreeEvent::RecoveryCandidate { id, path, status }`
announces it, for host ownership. The event carries that identity, the addressed
editor through `id.instance()`, a bounded file location, and
`WorktreeRecoveryStatus`. The status is `Current`, `FileChanged`, or `FileGone`.
`WorktreeEditor::recovery_candidates` lists every candidate that still waits,
newest first for each file. The host decides each one through
`WorktreeEditor::decide_recovery` with `WorktreeRecoveryDecision::Restore`,
`Discard`, or `Defer`. The method returns a `WorktreeRecoveryError` when it
accepts nothing. The cases are a wrong instance, a stale identity, a buffer that
already has an unfinished decision, or a full event queue. The file work runs on
a worker, so the result arrives as `WorktreeEvent::RecoveryDecided { id, outcome
}`. The outcome is a `WorktreeRecoveryOutcome` or a `WorktreeRecoveryRefused`.
The reason is one of these: a running editor holds the record, the record is
gone, the buffer closed, or a file operation failed.
A record of a large file refuses Restore with `BaselineChanged` when its file is
gone or did not load completely. Restore is one undoable
replacement for each status, and the restored record becomes the record of the
editor. Discard deletes only the addressed record and keeps the buffer text.
Defer keeps both values, and the candidate stays listed (D-018, D-019,
[`files.md`](files.md)). `WorktreeEditor::record_warning` writes one warning of
the host into the editor log. These filesystem capabilities exist only with the
`worktree` feature. `MemoryEditor` remains filesystem-free and publishes no
recovery identity or event.

`WorktreeCompletion` carries that identity privately. `WorktreeEditor::apply`
returns `Result<WorktreeUpdate, WorktreeApplyError>`. A wrong editor returns
`WorktreeApplyErrorKind::WrongInstance`. It does so before it advances elapsed
time, releases or consumes a reservation, changes visible state, applies a
service result, or publishes an event. The error retains the completion, and
`WorktreeApplyError::into_completion` returns it for routing to its owner.
Facade signatures expose no `kvim-tui` identity, completion, result, or error
type.

The legacy `EditorDriver` validates its `Session` at `dispatch`, `apply`,
`shutdown`, and drain completion. These host-routable methods return
`DriverError::WrongInstance` in every build profile. `WorktreeEditor` owns its
session and driver together, so its internal dispatch and shutdown pairings are
infallible after construction. Its public `apply` returns `EditorApplyError`
for a completion from another instance.

`WorktreeCapabilities` defaults Git, watcher, language, and clipboard policies
to `Disabled`. The facade starts none of those services by default.
`ServicePolicy::BuiltIn` selects the supported production implementation and
makes startup mandatory. A requested language service or watcher that cannot
construct fails `open` with a facade-owned `WorktreeOpenErrorKind` and keeps its
private source chain. `ServicePolicy::BestEffortBuiltIn` selects the same
implementation but degrades a language construction failure to unavailable
language behavior. A watcher startup failure reports that no watcher runs, then
the editor remains usable and the refresh command reads the workspace by hand.
File open, edit, render, and save remain available in both cases. The
standalone uses best-effort built-in language and watcher services. It uses
required built-in Git and clipboard policies. Git has no opening operation, and
clipboard command availability is a runtime process outcome, so both policies
remain active after the editor opens. The facade
reports runtime service outcomes through its ordinary editor events.
Filesystem file open, edit, render, and save remain core worktree behavior.

The host owns terminal lifecycle, terminal input, signals, raw mode, alternate
screen, panic restoration, cursor application, and final redraw scheduling.
The facade owns no such terminal operation.

`kvim-tui` is the internal presentation implementation behind the optional
worktree facade. Its `#[doc(hidden)]` adapter modules are non-contract seams for
`kvim-embed` only. New hosts use `kvim-embed`.

`ConfirmedAction` remains private to `kvim-tui`. It maps the answer identity of
Kvim's internal confirmation dialog to the destructive continuation after the
user selects the affirmative named choice. The generic dialog state and
placement stay in `kvim-ui`; the supported facade lifecycle stays in
`kvim-embed`.

### File Reach

[`large-files.md`](large-files.md#the-facade) owns the target of the facade for a file above the threshold (D-046).

`WorktreeEditorBuilder::file_reach` states which files the file commands reach
(D-027).

- `WorktreeFileReach::Workspace` is the default, because the host gave one
  worktree. A path outside the root is refused, also through a link.
- `WorktreeFileReach::AnyPath` opens and saves every file that the user names.
  The `kvim` binary selects it. A definition jump then also reaches a file
  outside the root.

[`files.md`](files.md#files-outside-the-root) owns the rules of such a file. The
file sidebar, the search, the Git marks, and the file operations of the sidebar
stay inside the root for both values. `WorktreeEditor::open_file` takes a
contained path for both, and a link there follows the reach.

A file location in an event is a `kvim_path::FileLocation`. A contained file is
`Contained` with its relative path. A file outside the root is `Outside` with its
absolute path. No relative path names such a file. `EditorStatusSnapshot::path`
is `None` for it, and `EditorStatusSnapshot::outside_path` names it.

## Audit Invariant Ownership

Each audit item has one primary document owner. The listed owner records the
required invariant before implementation changes it.

| Finding | Owner | Required invariant |
|---|---|---|
| KV-A01 | `responsiveness.md` | A committing operation reports its actual durable outcome after commit begins. |
| KV-A02 | `text-model.md` | Text-derived requests carry stable buffer identity, generation, and version. |
| KV-A03 | `text-model.md` | The load decides the storage of a buffer, and no later transition changes it. |
| KV-A04 | `files.md` | Filesystem operations report `Unchanged`, `Committed`, or `Indeterminate` and reconcile uncertainty. |
| KV-A05 | `embedding.md` | Instance identity is validated in release builds before result application. |
| KV-A06 | `embedding.md` | High-level editors own bounded execution behind facade-owned values. |
| KV-A07 | `embedding.md` | Memory and worktree editors remain separate capability contracts. |
| KV-A08 | `language-services.md` | Public language construction validates every declared bound, identity, and service root. |
| KV-A09 | `settings.md` | Public settings and bounded value construction establish their invariants in release builds. |
| KV-A10 | `architecture.md` | Consumer and feature gates prove supported package contracts. |
| KV-A11 | `language-services.md` | No-grammar and grammar feature behavior remains documented and valid. |
| KV-A12 | `text-model.md` | Lower crates publish values that own their meaning and preserve text invariants. |
| KV-A13 | `architecture.md` | A supported setting has production behavior; the stale wrapping setting was removed before release. |
| KV-A14 | `architecture.md` | A supported public path has production behavior; stale paths are removed before release. |

## Host Composition Contract

`WorktreeBindingMode::FacadeResolved` keeps physical resolution inside kvim and
uses `BindingProfile::Standalone`. `WorktreeBindingMode::HostResolved` selects
`BindingProfile::Embedded`, publishes its bounded `BindingManifest`, and makes
the host the only owner of physical key and paste arbitration. In that mode,
`WorktreeEditor::input` rejects key, paste, and unsupported raw input before
mutation. Resolver-independent resize input remains accepted.

`WorktreeInput::Resize` carries a size and no position. The editor keeps the
origin of its accepted rectangle and takes the new size. So an editor that a
host placed away from the origin stays in its place. `WorktreeEditor::resize`
moves the rectangle. A size without a cell changes nothing and returns
`WorktreeUpdate::Unchanged`. A terminal can report such a size for a moment. Its
next report carries the real size.

The direct `command`, `literal`, and `paste` methods are semantic APIs. They do
not run or claim a physical binding. Hosts can use them for menus, command
palettes, and already-arbitrated text. A physical resolver result instead uses
`semantic_dispatch`, which validates the addressed instance, context
generation, active focus scope, and active picker overlay before mutation.

The host reads `binding_context` after each transition. It contains the current
semantic phases, active scope, optional picker overlay, generation, and the
host-supplied reserved escape key. Static `Pending` belongs only to the host
resolver. `TextObjectPending` updates kvim's semantic text-object phase.
Complete, text fallback, unbound, and interrupted decisions retain their typed
meanings at the facade boundary.

An interrupted decision changes no editor state. It returns an instance- and
generation-bound `CancelPendingProposal`. `cancel_pending` rejects a wrong
instance, stale generation, or idle context before mutation. A successful call
closes prompts and confirmations, clears counts, operators, registers, and text
objects, advances the generation, and
only then returns an idle `CancelPendingResume`. The host changes focus only
after that resume succeeds.

The host-global scope and merged host registry are facade features in
host-resolved mode. `WorktreeBindingModel` merges bounded host-global,
host-leader, focused-context, and kvim manifest bindings into one generic
`kvim-keymap::Registry`. It projects each binding into a deterministic effective
scope before registry validation. Duplicate sequences and unreachable prefixes
therefore fail with typed errors, independent of registration order.

A host names its own tables. `WorktreeHostScope` is one opaque host table index,
and `WorktreeMergedScope::Host` carries it exactly as
`WorktreeMergedScope::Editor` carries one kvim context. A host surface that
holds several modes therefore contributes one table for each mode. One sequence
means one thing in each of them. Two host modes that bind the same sequence are
no conflict. A duplicate inside one host table still fails.
`WorktreeHostScope::CHAT` is the first table, which a host with one flat surface
uses. `WorktreeBindingModel::host_context` projects the focused host table, and
`chat_context` is that call over `CHAT`. Kvim reads the index and never the
meaning behind it, so a host concept stays opaque to kvim.

The host-global scope receives first refusal through the existing
`DispatchContext` order, in every host table. A host focus includes host groups
but no editor group. Editor focus includes host leader and focused
contributions only in Normal, Visual, and sidebar contexts. Insert, picker, prompt, confirmation,
register-selection, and operator-pending contexts retain kvim input ownership.
The model publishes owner
and semantic group labels for each command. A label has no length bound: the
host draws it and clips it at the column of its own overlay. Hosts use the existing `Resolver`
or `WorkspaceComposer` for dispatch, pending continuations, interruption hints,
and one which-key model; no facade resolver runs in parallel.

The binding tables have no count bound (D-022). Neovim has no limit on the
number of mappings, and a declared table is as long as its source in the host.
This holds for the host bindings of one model, for its host tables, and for its
conflict overrides. It holds for the overrides of a `BindingProfile`, and for
the merged registry. One bound remains: a key sequence holds at most 50 keys,
the length of one Neovim mapping (`:help limits`). `PENDING_KEYS_MAX` and
`kvim_keymap::SEQUENCE_KEYS_MAX` both hold this value.

Composition rejects duplicate and strict-prefix conflicts by default. An
explicit override identifies the effective scope, physical sequence,
and addressed host or editor command that wins. Composition rejects stale,
nonexistent, ambiguous, uncovered, or contradictory overrides. It never uses
registration order. Host and editor identities remain distinct when their
string identifiers are equal.

`WorktreeBindingModel::editor_context` validates the current
`WorktreeBindingContext`, then projects it with its picker overlay. The
host-supplied reserved escape key must resolve to one complete host-global
command. Missing, pending, editor-owned, or ambiguous escape bindings fail with
a typed error. The picker scope therefore precedes the focused prompt scope.
Ordinary editor contexts publish no overlay.

A host may ultimately compose input routing for editor, chat, and other
surfaces. Kvim also supports the existing facade-resolved path in which kvim
owns resolution and which-key presentation.

`BindingProfile::Standalone` preserves the current preset.
`BindingProfile::Embedded` disables host-navigation conflicts by semantic
command identity, while keeping semantic commands
available. Binding overrides reject duplicate sequences and unreachable
prefixes.

`WorktreePresentation` independently selects command-line, statusline,
which-key, file-sidebar, and recovery-question ownership. `standalone()` and the
default keep all five surfaces embedded. `integrated_host()` assigns all five to
the host.
Builder methods support every mixed combination, and construction fixes the
choices for the editor lifetime.

The effective resolver still owns which-key presentation. Facade-resolved
input requires embedded which-key. Host-resolved input requires host-owned
which-key. `WorktreeEditorBuilder::open` returns
`WorktreeOpenErrorKind::Presentation` before worktree or live editor state
exists for either inconsistent combination.

A host-owned command line additionally requires `WorktreeCommandSurface`.
Opening without that marker returns `WorktreeOpenErrorKind::CommandSurface`
before root validation or live state construction. A host-owned statusline
requires no callback or capability.

Kvim realizes presentation before it constructs the private session.
Host-owned command and status rows have zero height and become body rows.
Host-owned file-sidebar presentation prevents creation of the private sidebar
region. Kvim therefore writes no blank placeholder cells for host-owned
surfaces. Embedded ownership keeps the existing chrome, sidebar, cursor,
viewport, and which-key behavior.

`WorktreeEditor::file_sidebar_snapshot` returns `None` for embedded ownership.
When the host owns the sidebar, it publishes the facade-owned rows. Each row
carries a stable semantic identity derived from its validated contained path or
its parent and notice kind. The root label, the depth, and the paths have
published bounds; labels and the snapshot row list have none. Rows also carry
kind and expansion/loading state, selection, Git state, symbolic-link state, and
held or generated dimming. They also carry typed notice kind and a bounded
search span in Unicode scalar-value character positions. They also carry
semantic icon role and the exact one-cell icon glyph used by Kvim. Notice rows
carry no path. Snapshot reads copy loaded state only and perform no filesystem
or Git work.

`FileSidebarCommand::Select` accepts a current `FileSidebarRowId` for pointer
selection. Only selectable entry identities can move selection. A notice,
missing, stale, or inert identity returns `FileSidebarOutcome::NotSelected` and
leaves the current selection unchanged.

`WorktreeEditor::file_sidebar_command` accepts bounded movement, expansion,
collapse, refresh, activation, and focus-boundary commands. Directory and Git
work continues through `dispatch`, `ready`, and `apply`, including existing
request identity and obsolete-result rejection. Activation queues the selected
contained file in the editor. Embedded sidebar ownership refuses this host
command path and keeps existing rendering and input behavior.

The host owns sidebar placement, width, visibility, and focus order. It can draw
its own tree and kvim's snapshot as separate regions. Kvim accepts no host rows
and performs no merge. `crates/kvim-embed/examples/host_sidebar.rs` demonstrates
this two-tree composition, the normal `dispatch`, `ready`, and `apply` work
loop, search, match spans, and semantic page movement.

The status snapshot is now a supported publication, not a planned addition.
`WorktreeEditor::status` returns a cheap borrowed `EditorStatusSnapshot` for one
`WorktreeInstanceId`. It includes the editing mode, active contained or outside
path, modified state, and one-based logical cursor position. It also includes
access, bounded diagnostic counts, and formatter availability with
format-on-save state. It contains no preformatted labels or private
implementation values. The host polls it after an applied transition, typically
after `WorktreeUpdate::Redraw`; no separate status event exists.

Embedded statusline rendering and facade publication derive mode, cursor, and
formatter state from the same semantic session facts. A host-owned statusline
still reserves zero rows.

The addressed command catalog is now a supported publication.
`WorktreeEditor::command_catalog` returns one bounded `EditorCommandCatalog`
for the current instance and input generation. Descriptors contain stable typed
identities, canonical and qualified names, aliases, descriptions, argument
schemas, current availability, and completion capability. Host and editor
commands remain separately addressed when their unqualified names collide.
Kvim parses and validates the selected editor command line.
The catalog holds one descriptor for each `EditorCommandId`, and every command
line that kvim parses has an identity. `EditorCommandId::ALL` lists them in
catalog order, and `EDITOR_COMMAND_DESCRIPTORS_MAX` is its length. The number of
commands is the bound, so the catalog has no separate limit.
`execute_addressed_command` rejects wrong-instance, stale-generation,
unavailable, and identity-mismatch requests before mutation. Worktree path
completion remains asynchronous work for the command-line lifecycle.

Host-owned command-line opening and completion sessions are supported.
`Command::OpenCommandLine` returns `WorktreeInputRequest::OpenCommandLine` with
one facade-owned `EditorCommandSessionId`; kvim opens no internal prompt.
`EditorCommandCatalog::complete_names` performs bounded pure name and alias
completion. `request_command_completion` sends contained-path work through the
normal `dispatch`, `ready`, and `apply` lifecycle. Each answer carries editor,
session, and host request identity. A newer request cancels the previous slot,
and the publication gate rejects obsolete work. `close_command_session`
cancels the active slot. The host owns line text, cursor, candidate selection,
and history. It must close the session before a prompt focus change, using the
same cancel-before-focus ordering as other pending input.

### Editor Sidebar Publication

Host-owned sidebar rows publish bounded identity, path, depth, kind, loading,
selection, Git, and symlink facts. They also publish held or generated dimming,
typed notice kind, character-indexed search match, semantic icon role, and exact
icon-glyph facts. Kvim publishes its tree separately and never accepts or merges
host tree rows. `FileSidebarCommand::Select` selects a current selectable row
identity. It returns `FileSidebarOutcome::NotSelected` without moving selection
for a stale, absent, notice, or inert identity.

A host names an outside change with `WorktreeEditor::report_source_change`. A `SourceChange`
holds a contained path, a `ChangeSource` label of at most 255 bytes, and optional one-based ranges.
The call checks the file at once, and a buffer with unsaved changes merges the change.
The next outside change of the file takes the label, which `Space gp` and the change list show.
Ranges that fit the text after the check replace the computed hunks. Otherwise the computed hunks stay.
`take_source_change_result` reports whether a change took the label. `follow_state` reports follow mode.
[`changes.md`](changes.md#the-facade-and-the-hook-for-a-host) owns the behavior (D-045).

`crates/kvim-embed/examples/report_source_change.rs` names one change and waits for its label.

A file above `files.large_file_bytes` opens as a large file, and the editor never holds its whole text.
`WorktreeEditor::buffer_text_state` reports the storage of the active buffer, its load state, and its size.
`BufferStorage::Large` carries a `BufferLoad`, so a host draws its own load indicator from the read bytes.
`WholeTextServices` tells whether the language server, the formatter, the commit marks, and the merge run.
A host reads text with `request_buffer_text` and takes the result with `take_buffer_text`.
A whole buffer answers at once. A large buffer answers after `dispatch` and the completions of its worker.
`BufferTextRange::Whole` of a buffer above the threshold returns `BufferTextRefusal::Large`.
A line range above the threshold ends as `BufferTextOutcome::TooLong` and reads no text.
A reported change of a large file ignores the ranges of the host, because its growth names the new lines.
A replaced large file opens again, and `take_source_change_result` returns `SourceChangeResult::Reloaded`.
Each of these enums is exhaustive, because each variant demands a decision from the host (D-040).
[`large-files.md`](large-files.md#the-facade) owns the behavior (D-046).

`crates/kvim-embed/examples/large_file.rs` opens a large file, follows its load, and reads two lines.

The facade also owns one optional generic source presentation. A presentation names one
contained path and a bounded, nonempty, ordered annotation list. Each annotation holds a
bounded message and a one-based inclusive line range. Construction rejects zero, reversed,
out-of-representation-bound ranges, empty lists, oversized lists, and oversized messages.

`WorktreeEditor::present_source` validates the complete request before replacing visible
presentation state. It selects the first annotation. `next_source_annotation` and
`previous_source_annotation` move without wrapping. `clear_source_presentation` removes only
this presentation. A cheap snapshot publishes the selected index, count, message, range, and
path.

A presentation against the current file validates all ranges against the current in-memory
buffer. It does not reload the file, including when that buffer is dirty. A request for another
file refuses while the active buffer is dirty. Otherwise, it uses normal bounded file-open work.
The old presentation remains visible until the open completes and every range validates. A
failed open or invalid completed request preserves the old presentation and publishes a typed
completion event. Closing the editor before application produces a typed no-editor refusal.
Kvim never clamps a source range: clamping could mark unrelated text.

The presentation state remains available when another file becomes active. Its snapshot still
names the presentation path. The panel, range decoration, viewport row, and navigation become
dormant until that exact path is active again. Dormant navigation returns a typed wrong-file
refusal and changes no selection or cursor. Returning to an unchanged target restores the held
presentation. An edit of the target clears it. A reload keeps it only when every range still fits;
otherwise, the reload clears it rather than clamping a range.

Kvim places the cursor at the first line of the selected range. It reserves one
panel row from the focused source viewport when at least two body rows exist. It
scrolls that viewport until the range starts three rows below its top, so the
reader sees the code above the range. The end of the file clamps that offset. A
range that fits the viewport gives up context rows to keep its last row visible.
A range that is taller than the viewport keeps its context rows. The embedded
profile reaches the same navigation from Normal mode through `]a` and `[a`. The
standalone profile leaves both keys unclaimed. No scope of either profile binds
`Ctrl-]`. See [`input-actions.md`](input-actions.md). Kvim paints the range as
source decoration with its own semantic theme role. This decoration changes no
text, offsets, or line mapping and remains distinct from diagnostics. Kvim also
paints a compact message and `current/total` panel in its reserved row. It owns
the panel geometry, sheds the message before the counter in narrow areas, and
omits the panel when fewer than two body rows exist. Rendering reads held
visible state only and performs no input or output.

`kvim-tui` implements presentation privately and does not define another
supported high-level integration.

## Host Responsibilities

The host owns:

- the set of worktrees, sessions, and visible surfaces,
- workspace state and focus policy outside each editor,
- terminal lifecycle and terminal events,
- polling facade readiness and applying returned completions,
- surface composition and final event effects,
- cursor application and redraw scheduling,
- the `ropey` features of its build.

kvim needs `ropey` without the `cr_lines` and `unicode_lines` features. Both are
default features of `ropey`. Cargo merges the features of one dependency over a
complete build. Thus a host that depends on `ropey` 1 must set
`default-features = false`, and so must each of its dependencies. If one of them
does not, kvim panics when it makes its first buffer. See
[`text-model.md`](text-model.md).

Each `WorktreeEditor` owns a private Tokio executor and its bounded worker,
process, and event capacity. The host selects those bounds with
`WorktreeCapacity`. The host can enable built-in watcher, language, Git, and
clipboard capabilities through `WorktreeCapabilities`. These services are
optional. The standalone `kvim` binary enables the production policies that it
uses. See [`clipboard.md`](clipboard.md).

The standalone binary is one such host. It is the only layer that owns raw mode,
the alternate screen, standard input, standard output, and the terminal event
stream. It is also the only layer that owns termination signals, panic
restoration, cursor application, redraw scheduling, and shutdown order.
`kvim-tui` owns none of these.

The host must not ignore `SIGCHLD` while the editor runs. With an ignored
`SIGCHLD` the system drops the exit status of each child process. So the
formatters, the Git reads, the clipboard programs, and the language servers of
the editor all fail with "No child processes". Still, kvim never changes the
signals of its host. The standalone binary installs a handler at its start. See
[`responsiveness.md`](responsiveness.md).

The host keeps every event loop free from filesystem, process, Git, LSP,
formatter, and Tree-sitter work. `WorktreeEditor::dispatch` submits queued work
to the facade-owned bounded executor without blocking the host loop.

## Facade Execution Responsibilities

The facade creates one private runtime during `WorktreeEditorBuilder::open` and
starts no detached task. It tracks every submitted task until completion or
cancellation.

One private owner type holds that runtime together with the value that it
serves: the editor, and later its drain. No other type holds a runtime. The
owner keeps these rules for a host with one thread, with several threads, and
without a runtime of its own:

- `open` checks the root and the rectangle before the runtime starts.
- A drop never waits for a thread of the private runtime. A host can therefore
  drop an editor, a drain, or one of their futures inside its own asynchronous
  context, as `select!` and a timeout do. Such a drop gives up the writes that
  did not end.
- A synchronous call enters the private runtime for its own length only.
-  `ready`, `close`, `shutdown`, and `WorktreeDrain::complete` enter the private
  runtime inside each poll and leave it before the poll returns. The runtime of
  the host stays the current one between two polls. So a task that the host
  starts runs on the host runtime. Several editors can wait in one `select!`.

Closing one editor cannot cancel or drain another editor's services. Every
completion carries its instance identity. Several editors can use one root or
different roots without sharing request or cancellation namespaces.

Shutdown consumes the editor. It rejects new work, cancels the work that commits
nothing, closes optional services, and waits for tracked work until the supplied
deadline. If the deadline expires while mandatory delivery remains, shutdown
returns a bounded, must-use `WorktreeDrain`. An accepted write is never cancelled
(D-023). The drain owns the private runtime,
remaining tasks, reservations, and event delivery until `complete` returns.

## Embedded Editor

`WorktreeEditor` owns visible editor state for one explicit worktree root.
`WorktreeAccess::ViewOnly` rejects text and filesystem mutation.
`WorktreeAccess::ReadWrite` permits normal editing and bounded workspace writes.

Every command carries one `CommandAuthority`: `Read`, `Text`, or `Workspace`.
`kvim-input` owns that classification, and its match is exhaustive, so a new
command cannot reach an editor without an authority decision. A view-only editor
refuses every command above `Read` before any owner sees it. It refuses literal
text, paste, save, format, and workspace mutation at their own entry points as
well. So no second path reaches the buffer or the filesystem. An open question
and an open prompt line still accept literal text, because neither one changes a
file.

The editor accepts resolved surface commands, literal text, bounded paste, and
time. It does not run another key-sequence resolver. Input reduction returns an
`InputContextSnapshot` that the shared resolver uses for the next input.

The facade reserves one mandatory event slot before each save or workspace
mutation. It also reserves one slot before it accepts a recovery decision, for
the `RecoveryDecided` event. A recovery checkpoint itself uses the dedicated bounded
committing worker lane and does not delay ordinary open or save work. The
facade publishes its recovery event only after off-loop validation identifies a
candidate record. A `Committed` result consumes that slot and applies the staged visible
transition. An `Unchanged` result releases it and reports the causal failure.

An `Indeterminate` result consumes the slot with
`SaveReconciliationRequired` or `WorkspaceReconciliationRequired`. It preserves
dirty or stale visible state and starts bounded reconciliation through the
existing reload and tree-refresh requests. The facade never applies staged
mutation path updates from an indeterminate result.

`WorktreeEditor` is the public facade of one instance. `WorktreeEditor::builder`
takes the validated root and the first rectangle, because both bound what the
editor can reach. Every other setting has a default. `open` returns a typed
geometry error for a rectangle without cells, and it builds the model and the
driver of one instance together. `WorktreeEditor::shutdown` consumes the editor
and returns `WorktreeShutdown`. `Finished` holds every remaining
`WorktreeEvent`. `Draining` holds one `WorktreeDrain`, which owns mandatory
events from committed work and keeps the private runtime alive until
`WorktreeDrain::complete` returns them.
`crates/kvim-embed/examples/worktree_editor.rs` is one complete host of one such
editor.

The editor offers two explicit input paths. `WorktreeEditor::input` accepts
normalized terminal-neutral input and resolves kvim's built-in key tables
inside the facade. This path preserves prompt, confirmation, count, operator,
register, and text-object state.

A host that owns a resolver can instead call `WorktreeEditor::command` with the
resolved command, count, and register. `None` names the unnamed register. The
facade validates a supplied register before it changes editor state. The host
must forward the register carried by its resolution result. A host that drops
that name sends the operation to the unnamed register. See
[`clipboard.md`](clipboard.md).

The host scope type must distinguish every `BindingScope` that the preset uses.
Kvim reuses one key across several tables. `j` is the clearest case. It reaches
`MoveDown` in Normal mode, a different motion in the sidebar, and a motion under
a waiting operator in the operator-pending table. A host scope type that
collapses two of those tables onto one hands `Registry::from_bindings` two
commands for one sequence in one scope. Construction then fails with
`RegistryError::DuplicateSequence`, at startup and never at dispatch. The safe
shape is one host scope variant for one `BindingScope`, for example a host enum
variant `Editor(BindingScope)`.

`Resolver::idle_which_key` lists the top-level bindings of every scope of a
context, with no pending prefix. A host that binds its own escape in the
host-global scope should read this method too. It is what keeps that escape
discoverable beside the editor's own bindings. See
[`input-actions.md`](input-actions.md).

`WorkspaceComposer::idle_which_key` is the same list for a host that composes
its workspace through the composer. It builds the context itself, from the
overlay ownership, the host-global scope, and the published context of the
surface that owns input. So the host rebuilds no context of its own. The call
takes no elapsed time and changes no state, because the which-key delay and the
overlay state govern `WorkspaceComposer::which_key` alone.

A pending prefix answers two lists, and the host draws them apart.
`WhichKeyView::hints` names the keys that continue the sequence.
`WhichKeyView::interruptions` names the keys of the preceding scopes that
abandon it. `WorkspaceComposer::which_key` returns that same view, so a host
reaches both lists from the one resolver that resolves its keys. Never draw an
idle hint among the extensions of a pending prefix. Read the interruption list
there instead, because every key of that list runs at that moment.
See [`input-actions.md`](input-actions.md).

The idle list can be long. Kvim's own preset holds 81 distinct first keys in
Normal mode, 56 in Visual mode, and 48 in the sidebar. The list spans up to
three scopes. `WhichKeyOverlay` pages the list and has no bound of its own.

One frame of columns holds far fewer rows than that bound. The overlay pages an
accepted list. `WhichKeyOverlay::at_page` names the page. The render returns one
`kvim_ui::WhichKeyPlacement`. It names the drawn rows, the size of the list, the
drawn page, and the number of pages. Its `WhichKeyRowPlacement` values carry
each visible source hint index and the exact clipped, half-open row rectangle
used by rendering. `row_at` uses those rectangles for pointer hit-testing. Bind
one key that steps the page, and paint the reported position beside the overlay.
See [`input-actions.md`](input-actions.md).

`WhichKeyOverlay::new` takes one `kvim_ui::WhichKeyFooter` and one
`kvim_ui::WhichKeyMarker` beside the hints. Supply the breadcrumb of the keys
the reader already pressed and the legend of the keys that navigate the overlay.
Supply also the marker glyph that points from a key to its label. The widget
names no text and no color of its own, so a host that supplies none draws an
empty footer and no marker column. The legend has no bound of its own, and the
footer clips it at its width. See [`architecture.md`](architecture.md).

`BindingScope::RegisterSelection` binds no key. It waits for one register name,
so any input that neither a binding nor its text fallback takes ends it. The
scope states that rule itself, through `kvim_keymap::UnboundInput::Cancels` in
the published `kvim_keymap::InputContextSnapshot`. A host that owns the resolver
states the same rule for a scope of its own, so it spends no host-global chord
on the cancel. `BindingScope::unbound_input` returns the declaration of every
kvim scope. A host that maps kvim's scopes onto its own tables must carry that
value into the snapshot it publishes.

The resolver answers such input with `Dispatch::Cancelled`, and the composer
answers it with `Composition::Cancelled`. The host closes the named scope and
runs no command. The declaration changes no precedence, because the resolver
reads it only after every scope of the order and after the text fallback. A
host-global binding, an extension of a pending prefix, and an interruption all
still win. See [`input-actions.md`](input-actions.md).

### File Sidebar Support

Embedded sidebar ownership renders the built-in file tree as part of the
complete editor surface. Host-owned sidebar ownership removes that region and
publishes `FileSidebarSnapshot` with bounded semantic rows.
`WorktreeEditor::file_sidebar_command` accepts semantic movement, expansion,
collapse, refresh, activation, and focus-boundary commands. Directory and Git
work still uses facade dispatch, readiness, and application. The host owns
placement and painting. Kvim does not accept host rows or merge host and editor
trees. Generic bounded sidebar components remain available in `kvim-ui`.

A host-owned sidebar can use `begin_file_sidebar_search` to obtain one opaque
`FileSidebarSearchId`. The host presents its query even when the command line
is embedded or host-owned. A host-owned command line still requires
`WorktreeCommandSurface`; sidebar search does not require that capability.
`accept_file_sidebar_search` and `update_file_sidebar_search` take a query of
any length and never cut it. An empty
accepted or updated query ends the active search. `cancel_file_sidebar_search_prompt`
cancels only the addressed open prompt. It does not end an accepted search.
`end_file_sidebar_search` ends the addressed accepted search.

The host draws every row from `FileSidebarSnapshot`. A matching label publishes
`FileSidebarLabelMatch` through `FileSidebarRow::matched_characters`. Its start
and length count label characters, not bytes or terminal cells. The host uses
`next_file_sidebar_match` and `previous_file_sidebar_match` to select matches.
They preserve Kvim matching and wrapping rules. A missing match returns
`FileSidebarSearchOutcome::SearchMissed`.

A search identity addresses one editor. A newer prompt makes an older open
prompt stale. `FileSidebarOperationError::WrongInstance` and
`FileSidebarOperationError::StaleSearch` occur before a sidebar mutation.
Host-sidebar search and page operations return
`FileSidebarOperationError::Embedded` when the sidebar is embedded.

Before page commands, the host records the current visible sidebar body with
`record_file_sidebar_viewport`. The height excludes host chrome such as tabs,
headers, and command rows. Kvim derives distances after this update. The host
uses `move_file_sidebar_half_page_up`, `move_file_sidebar_half_page_down`,
`move_file_sidebar_full_page_up`, and `move_file_sidebar_full_page_down`.
The host does not calculate a page distance. Page movement keeps an accepted
search active.

The internal row painter reserves the first cell for the selection mark and the
last cell for the Git mark. It draws the selection mark only while the sidebar
has focus. An unfocused sidebar keeps that cell blank and retains the selected
row band, so focus changes move no row content.

When a label reaches the reserved Git cell, the final three visible text cells
fade toward the effective row background. The Git mark retains its own style in
the last cell. Short labels retain their normal color. These rules apply to the
built-in complete surface. They do not publish file-row payloads or a custom row
painter through `WorktreeEditor`. [`windows.md`](windows.md) owns the selection
mark rule.

`kvim-tui` still contains component-level completion models and painters. These
are lower-level presentation APIs, not payloads of the supported worktree
facade.

The host supplies a `ratatui::Rect` and `ratatui::Buffer` for rendering. The
editor accepts one explicit rectangle first, because the layout, the viewports,
and the cursor all follow that rectangle. It writes only inside that rectangle.
It validates that the rectangle holds cells, matches the accepted rectangle, and
fits the buffer before changing any cell. Invalid geometry returns a typed error
and leaves the buffer unchanged.

Rendering returns an optional cursor position and cursor-shape request. The
host decides whether to apply either request. The editor names its own cursor
shape and owns no terminal sequence.

### The Prompt Line

A prompt reads one line of text. kvim publishes the verbs of that line already.
It publishes the line itself, so a host holds both halves and no host writes a
line without a cursor.

`kvim_input::EditedLine` is that line. It holds the text and one cursor
position, and it owns every change of the text, so the two can never disagree.
The position counts characters, because a character is the unit that a reader
inserts and deletes. It never passes the number of characters of the text, so
it always names a character boundary.

`EditedLine::apply` takes one `PromptEdit` and reports one `LineChange`.
`TextChanged` when the text changed, `CursorMoved` when only the cursor moved.
`Unchanged` when the edit changed nothing, and `Deferred` when the line answers
no such edit. The three text edits and the six motions change the line. The two
completion keys, the accept, and the cancel report `Deferred`. A candidate list
and a prompt belong to the host and never to one line. `EditedLine::insert`,
`EditedLine::delete_backward`, `EditedLine::delete_word_backward`, and
`EditedLine::write` name the same edits directly, for a host that reads a key
table of its own.

`EditedLine::text` and `EditedLine::cursor` answer what a host edits.
`EditedLine::cursor_offset` answers the byte offset of the cursor. A ratatui
host passes the text and that offset to `kvim_ui::LineInput`, which measures,
clips, paints, and returns the terminal cursor position without a fake glyph.
The line counts characters and never cells, so terminal geometry stays in
`kvim-ui`.

The host states the bound. `EditedLine::opened` and `EditedLine::opened_at` take
the largest number of characters that the line accepts. That bound refuses
rather than cuts. An insert above it changes nothing and reports `Unchanged`, so
no reader loses a character in silence. `opened` places the cursor after the
whole seed, and `opened_at` places it where the host names.

The line names no prompt kind, no prefix, and no completion. The prompt of kvim
is that line plus its kind and its candidate list. So the command line, the
search prompt, the picker query, and the four file-tree prompts all edit through
the published rules. `crates/kvim-tui/src/session/prompt.rs` holds no second
cursor arithmetic.

[`input-actions.md`](input-actions.md) owns the rules and the bounds.
`crates/kvim-input/examples/edited_line.rs` holds one complete line model of a
host. `crates/kvim-ui/examples/line_input.rs` paints that shape and returns its
terminal cursor.

### The Candidate Menu

A prompt line offers candidates for the text that a reader typed. Then kvim
publishes that menu, so a host writes no second one and no second appearance can
drift.

`LineCompletion` is the model. `LineCompletion::open` takes the typed text, the
candidates of the host, the character bound of its prompt line, and one
`CompletionCycle`. The cycle names the direction of the key that opened the
menu. `LineCompletion::cycle` moves the selection and wraps at both ends.
`LineCompletion::selected` returns the candidate that the prompt line shows,
`LineCompletion::candidates` returns every candidate, and
`LineCompletion::selected_row` names the selected one among them.
`LineCompletion::outcome` reports one `CompletionOutcome`. It is `Missed` while
no candidate answered the line, `Completed` while one candidate answered it
alone, and `Listed` while several candidates need a choice.
`LineCompletion::into_typed` returns the typed text and drops the menu, so a
cancelled menu restores the prompt line exactly.

The typed text and every candidate are the text of one line without the prompt
prefix. The prompt paints its own `:` or its own marker in front of that line.
The model holds line text alone, and the painter draws the model alone, so a
prompt prefix reaches no row of the menu. A host that repeats its prefix inside
a candidate therefore shows the prefix twice, which is the defect that this
split removes.

`LineCompletion` is not a `kvim_ui::Selector`. A selector ranks candidates
against a query through `kvim-fuzzy`, keeps a viewport, and stops at the first
and the last row. A menu receives candidates that a producer already filtered by
the typed prefix. It ranks nothing, wraps at both ends, and restores the typed
text on a cancel. The two behaviours differ, so the facade publishes two types
instead of bending either one.

#### One Menu Painter

`kvim_tui::draw_completion_menu` paints one `LineCompletion` exactly as kvim's
own command line paints it. The call takes four arguments and reads nothing
else:

- the `ratatui::Buffer` that the host owns;
- the band that the menu may cover, which is the body band in kvim;
- one `Theme`, the palette that the host already holds for its own surfaces;
- the menu, which carries every fact that the painter draws.

The painter owns the layout. The menu takes the last rows of the band and starts
at the left edge of it. So it sits under the prompt line that it describes and
covers no band below. It keeps one cell beside its text on both sides, and it
carries no rail and no border. The selected row takes the popup selection color
of the palette.

The painter draws nothing while the menu holds one candidate alone, because one
candidate needs no choice.

`COMPLETION_ROWS_MAX` bounds the rows and `COMPLETION_COLUMNS_MAX` bounds the
width. A menu with more candidates than rows spends its last row on `...`. A
candidate wider than the menu loses its start behind a `<`. The candidate list
has no bound of its own: `LineCompletion::open` returns `None` only when no
candidate survives, and the menu scrolls over the rest.

kvim's own command line draws through this one call.
`crates/kvim-tui/src/render.rs` holds no second menu-drawing path, so the look
that a host reaches and the look that the standalone editor shows cannot drift
apart.

[`windows.md`](windows.md) owns the placement rule and the bounds.
`crates/kvim-tui/examples/completion_menu.rs` opens one menu over host-owned
candidates, cycles it, draws it, and cancels it.

### The Chrome Band

A statusline, a winbar, and every other one-row band hold parts that a narrow
terminal cannot all show. Which part goes first is a rule, and kvim publishes
it.

`kvim_ui::ChromeBand` holds that rule. A host lists one `BandSegment` for each
part, with the text it already rendered, the edge that the part sits against,
and one `BandRank`. `ChromeBand::placements` answers where every kept part sits.
The lowest rank sheds first, the highest rank survives every shed, and two parts
of one rank shed the later one first. The list has no bound of its own.
[`windows.md`](windows.md) owns the rule and the bounds.

The band names no subject, no color, and no glyph. A host fills it with its own
parts and paints them with its own palette. A host reaches these values in
`kvim-ui`, the crate that already holds `SidebarCanvas` and the other drawing
values. So the band adds no dependency to a host that draws kvim rows today.

The statusline and the winbar of kvim draw through this same band. So the
precedence that a host keeps is the precedence that the standalone editor shows.
`crates/kvim-tui/src/chrome.rs` and `crates/kvim-tui/src/buffer_view.rs` hold no
shedding rule of their own.

A statusline usually names the mode. `WorktreeEditor::mode` answers the editing
mode of the editor, and `Mode` renders its own label, so a host builds the mode
segment from that value.

`WorktreeEditor::input_context` answers a different question. It publishes one
`InputContextSnapshot`, and its `scope` names the owner of the keys. The owner
is `BindingScope::Mode(Mode)` while the editor holds them. It names a prompt,
the file sidebar, or the picker while one of those reads them. A host that
builds its mode segment from the scope alone therefore loses its mode label
whenever a prompt opens. The standalone editor keeps the mode on its statusline
through a prompt, and a host reaches the same fact through
`WorktreeEditor::mode`.

`crates/kvim-ui/examples/chrome_band.rs` is one complete host of one band.

## Confirmation Dialog Lifecycle

`kvim-embed` is the supported high-level host boundary for dialogs. A host opens
at most one bounded action-agnostic dialog through its editor facade. It
supplies a question, optional bounded body lines, named choices, and unique
direct keys. It also supplies a safe default, a safe cancel choice, and the
body-area `Rect` in which the dialog may render. The facade refuses invalid or
oversized input with a typed error. This includes a body too small for the popup
and a narrow-screen geometry that cannot satisfy the minimum layout.

The facade returns the caller-owned stable identity of the selected choice for
keyboard, cancellation, or pointer activation. `Enter` selects the focused
choice, while `Esc` and `Ctrl-C` select the safe cancel identity. A host must
not map the identity to a Kvim action; `kvim-tui` keeps `ConfirmedAction` private
and performs Kvim destructive continuations internally.

The facade returns one `DialogAnswer` with the caller-owned `DialogChoiceId`.
`MemoryEditorEvent::DialogAnswered` and `WorktreeEvent::DialogAnswered` carry
that answer. `take_event` drains it exactly once. A pending answer blocks another
open request until the host drains it. An explicit close returns no answer. An
accepted resize also closes without an answer when the fixed body no longer
fits.

An open dialog publishes `BindingScope::Confirmation`. The facade generation
changes when the dialog opens, changes focus, closes, answers, or invalidates
placement. The scope states input ownership only. It does not publish a
free-text resolver route. The dialog owns all input, including its rail and
padding. No event reaches a background surface or host-global binding.

No key answers a dialog that no frame showed. The facade consumes each key from
the open request until the first successful render. It does the same after an
accepted area change until the next render. A host therefore renders after it
opens a dialog. A host that uses `kvim_ui::Dialog` directly owns this rule
itself.

Rendering publishes the owner-supplied body area, popup `Rect`, body-text and
question rectangles, and the exact `Rect` of every visible choice. This is the
current placement only. Opening, focus movement, closing, answering, and resize
invalidate an older placement. Pointer input without a current placement is
consumed and changes no background state. The popup and dimming stay inside the
supplied body area. Host chrome stays unchanged unless the host includes it.
The lifecycle reads no terminal, clock, filesystem, process, or network state.


`WorktreeEvent` includes these facts and requests:

- `ActiveFileChanged`,
- `FileWritten`,
- `WorkspaceChanged`,
- `SaveReconciliationRequired`,
- `WorkspaceReconciliationRequired`,
- `RecoveryCandidate { id, path, status }`,
- `RecoveryDecided { id, outcome }`,
- `FileActivated`,
- `DialogAnswered(DialogAnswer)`,
- `RedrawRequested`,
- `OpenCommandLine(EditorCommandSessionId)`,
- `FocusBoundary(Direction)`,
- `CloseRequested`.

The host decides the effect of every editor event.

`RedrawRequested` and `ActiveFileChanged` are coalesced latches. Each one
reports current state instead of a history, so a burst consumes no queue slot
and can never saturate the queue. Recovery candidates use a separate queue
bounded by the editor buffer limit. A candidate that finds that queue full
stays pending and publishes after the host reads an event. Each candidate
publishes once, and again after `:recover`. The event exposes only its bounded
file location, neutral file status, and opaque facade identity. It never exposes
recovered text. It exposes an absolute filesystem path only for a file outside
the root. The bounded mandatory queue therefore holds the facts of durable operations alone.

A host decides a recovery candidate through `WorktreeEditor::decide_recovery`.
Each decision is valid for each file status. A refusal before acceptance
consumes no candidate. A refused file operation keeps the candidate, except when
the record is gone.

Command-line, focus-boundary, and close requests return from the synchronous
input reduction that produced them. One reduction reports one outcome: applied,
one host request, or one typed refusal.

A request that no reduction returned to a caller arrives as one event:
`OpenCommandLine`, `FocusBoundary`, or `CloseRequested`. These are the cases:

- a key that `WorktreeEditor::input` resolved, because that call returns only
  the redraw state,
- a held input that ran after its operation (`input-actions.md`), because its
  caller already got the answer "applied",
- a command line through `execute_addressed_command` or
  `execute_session_command`,
- a close or a quit that waited for its save, such as `:wq`.

A request reaches the host exactly once, through the reduction or through the
event, never through both. The three events are coalesced latches beside the
queue. The editor holds one current command session and one focus, so a newer
unread request of a kind replaces the older one. `CloseRequested` leaves behind
every other event of the editor. `WorktreeEditor::run_state` reports the same
end as a state. A refused operation performs no side effect. The event queue has
no fixed size. It holds one mandatory event for each operation that the host
started and did not drain yet. So no operation is refused for want of room, and
no event is dropped.

## Slow Work And The End Of An Editor

A file operation and an external formatter have no deadline (D-023). A host has
these calls:

- `WorktreeEditor::stop_waiting` does what `Ctrl-C` does. A host that resolves
  its own keys calls it for its `Ctrl-C`. The call changes nothing while the
  editor waits for nothing. Call `dispatch` afterwards, so the facade gives up
  the stopped job.
- `WorktreeEditor::take_unconfirmed_writes` returns each requested save and tree
  change that did not finish, and each one that `Ctrl-C` gave up at a quit
  (D-024). Call it right before the editor is consumed. After the last wait, show
  each `WorktreeUnconfirmedWrite::report`. It is `None` when the write
  finished.
- `WorktreeEditor::close` consumes the editor and waits for every write that the
  driver accepted, without a deadline. A shutdown never cancels such a write
  (D-023). A host that will not wait longer drops the future, which gives those
  writes up.
- `WorktreeEditor::shutdown(deadline)` consumes the editor and waits only until
  the deadline. It returns a `WorktreeDrain` while mandatory delivery remains.

`WAIT_NOTICE_DELAY` is the time after which the editor shows the notice of a
wait. [`responsiveness.md`](responsiveness.md#waiting-for-slow-work) owns the
rules. The [migration notes](architecture.md#migration-notes) list each change
of behavior or signature (D-012).

## Mandatory Event Lifecycle

A successful durable side effect has one mandatory event:

| Side effect | Mandatory event |
|---|---|
| Save | `FileWritten` |
| Create, delete, rename, copy, or move | `WorkspaceChanged` |

The driver reserves one outbox slot before it accepts an operation with a side
effect, so the mandatory event of the operation cannot be lost. The queue has no
fixed size, so the reservation never fails. A save can format first, and the
write itself holds the reservation.

Every accepted operation follows this state sequence:

`Reserved -> Running -> Committed -> Published`

Cancellation can stop `Reserved` or `Running` work before commit. For the
current runtime API, starting a committing blocking closure is its commit point.
Once that closure starts, the task reports its actual result and uses its
reserved slot before the driver can finish shutdown. Failure before commit
releases the reservation. The driver never detaches or aborts a task that can
be committed.

This sequence guarantees delivery after a side effect succeeds. Shutdown drains
all mandatory events or returns `WorktreeDrain`. It never reports complete while
a mandatory event can remain unpublished.

## Workspace Composition

`WorkspaceComposer<SurfaceId>` lives in `kvim-ui`, because that crate owns
generic split, sidebar, and which-key presentation and depends on `kvim-keymap`
alone. The composer combines:

- one generic split tree,
- generic sidebar regions,
- overlay scope and focus,
- one shared key resolver,
- which-key state.

The composer owns no surface instance, transcript, session, worktree list, host
command, or host-domain value. The host supplies opaque surface identities,
minimum dimensions, sidebar row metrics, input contexts, bindings, and styles.
Every surface enters the composer with the `InputContextSnapshot` that it
publishes, and the host republishes that snapshot after every input.

One reduction routes a key or paste to one host command, surface command,
interrupted command, typed text owner, pending sequence, unsupported input, or
unbound result. For plain, unmodified `Backspace`, the composer applies an
explicit ownership order before ordinary resolver dispatch: open overlay,
pending prompt, pending which-key sequence, then ordinary dispatch. Overlay and
prompt ownership beat pending-prefix back navigation even if those states
unexpectedly coexist. This preserves each prompt's empty-`Backspace` policy;
the composer does not replace prompt cancellation or the rename prompt's policy.
The composer performs the pending-sequence step internally in `reduce`, and does
not publish a general `step_back` or mutable resolver API. Modified `Backspace`
keeps its existing dispatch behavior.

`Composition::Interrupted` names the key that cancelled a pending sequence. A
complete binding of a preceding scope takes the key, so a host-global escape
can leave a focused surface. The composer clears only its resolver prefix. The
host resets semantic pending state before it runs the interrupting command.
A host-resolved `WorktreeEditor` supports this reset through
`semantic_dispatch` and `cancel_pending`; its facade-owned proposal and resume
also validate editor identity and context generation.

`WhichKeyOverlay` remains presentation-only. It draws the pending sequence and
its hints, but it does not own pending input or arbitrate physical keys. The
composer owns the shared resolver and keeps its mutation private. In particular,
`WorkspaceComposer::reduce` applies the composed-host plain `Backspace` order:
open overlay, pending prompt, pending which-key sequence, then ordinary resolver
dispatch. Overlay and prompt ownership take precedence over pending-prefix back
navigation, even if those states unexpectedly coexist. This narrow internal
operation does not become a general `step_back` or mutable resolver API.

A prompt remains responsible for its own `Backspace` behavior. The composer
therefore preserves prompt-specific empty-`Backspace` policy, including the
rename prompt's rule that an empty line stays open. See
[`input-actions.md`](input-actions.md).

The host supplies the elapsed time with each reduction, and that time reaches
the which-key overlay alone. `WorkspaceComposer::reduce` therefore takes the
same `Option<Duration>` that `Resolver::dispatch` takes. `None` states that the
host draws no which-key overlay. So pending input arms no timer, and a host that
reads no clock holds one composer, and one resolver, inside pure state.

An open overlay is not a pending phase. It owns the keyboard; it does not wait
for the rest of a sequence. The context that an overlay publishes to
`WorkspaceComposer::open_overlay` is therefore idle, even when the overlay reads
one line. The surface keeps its own prompt phase to itself. A context that is
not idle makes the overlay unclosable. This is because `close_overlay` addresses
the surface that owns input, which is the overlay. The only reset that empties a
prompt phase is that close.

An open overlay owns input while it stays open, so an overlay key never reaches
the focused surface below it. The focused region and the focused surface stay
unchanged while the overlay is open. This rule covers the focused scope alone.
The resolver still evaluates the host-global scope between the overlay and the
focused scope. So a key that the overlay does not bind can still reach a
host-global binding while the overlay is open. A host that binds keys in the
host-global scope must silence that scope itself while an overlay is open, with
`WorkspaceComposer::set_global_scope(None)`. Otherwise a host-global binding
fires while the overlay waits for its answer.

A focus or overlay transition that needs surface state returns one bounded,
addressed `CompositionEffect::CancelPending { surface, transition }`. Focus and
overlay ownership remain unchanged. A compatible host applies the effect
through its own surface reset contract and returns the reset
`InputContextSnapshot`. `resume_transition` then validates the transition,
surface, and snapshot before it commits focus or overlay ownership.

A split copies the surface of its source window, so the surface that owns input
does not change and no reset is needed.

`close_focused` commits at once and never returns `CancelPending`. A close needs
no reset handshake, because the surface that would have to reset is the surface
that goes away. Its count, operator, register, text-object, and prompt phases
die with the region. An open overlay keeps input ownership and its own state,
because no close removes an overlay. A close ends every waiting proposal, since
the topology that the proposal addressed changed under it; the host proposes
again after the close. A tree that holds one window reports
`CloseOutcome::LastWindow` and changes nothing. So the host decides whether its
workspace ends. [`windows.md`](windows.md) owns the tree behavior of a close.

One layout pass returns sidebar, surface, and overlay placements inside the
supplied rectangle, each one clipped to that rectangle. The which-key hints come
from the same resolver through one view of the shared registry. The host renders
each owned surface. The composer performs no input or output, starts no task,
reads no clock, and owns no terminal lifecycle.

### The Standalone Editor Uses The Worktree Facade

Standalone kvim hosts one `WorktreeEditor`. It explicitly selects
`WorktreeBindingMode::FacadeResolved` and `WorktreePresentation::standalone()`.
The binary owns raw terminal input, the crossterm backend, signals, cursor
application, redraw scheduling, and terminal restoration. The facade owns
visible state, standalone key resolution, embedded command-line, statusline,
sidebar, and which-key presentation, background execution, completion routing,
and consuming shutdown.

`WorktreeEditor::input` accepts normalized terminal-neutral input when
`WorktreeBindingMode::FacadeResolved` is selected. This includes the shared
pointer vocabulary: terminal-cell position, non-Shift modifiers, buttons, press,
release, drag, motion, and wheel. `WorktreeEditor::pointer` accepts the same
input in both binding modes because pointer dispatch does not use key
arbitration. `MemoryEditor::pointer` accepts the same one-surface pointer
vocabulary without terminal dependencies. A `WorktreeEditor` that owns its
window tree also answers a press and a drag on one published layout border by
moving that border. So an embedded editor resizes its own panes without a host
resize rule. [`windows.md`](windows.md) owns that rule. A host-resolved editor
instead uses `semantic_dispatch` for keys after its own physical arbitration.
The binary does not access `Session`, `EditorDriver`, runtime handles, or
completion payloads.

The composer remains available as a lower-level component for hosts that own
opaque surfaces and provide compatible context-reset behavior. It is not a
multi-surface `WorktreeEditor` facade. Its dedicated component example proves
the lower-level contract.

## External Use

An external host can consume syntax, LSP, keymap, UI, or the embedded editor
independently. Syntax highlighting requires no LSP, ratatui, editor, file,
project, or runtime session. LSP is optional for highlighting and editor use.
Cargo features let consumers disable unused languages and grammars.

Public crates support revision-pinned Cargo Git dependencies without a shared
parent workspace. Each supported package has an independent fixture under
`fixtures/consumer/`. Six facade fixtures drive complete memory and worktree
editor lifecycles. They also prove host-resolved composition, mixed ownership,
unified command/status/which-key, and host-owned sidebar. The external-consumer script derives remote mode from
the checked-out repository's `origin` and never
prints that URL. Pass `--repository-url` to select another repository. Run
`scripts/check-external-consumer.sh --local-source` to verify uncommitted local
changes without remote authentication. [`architecture.md`](architecture.md)
owns package stability, MSRV, ratatui compatibility, and the exact feature
matrix.

A consumer of a private repository needs three more settings. It sets
`net.git-fetch-with-cli = true` in its Cargo configuration. It does so because
Cargo's built-in libgit2 client fails SSH agent authentication with the error
`attempted ssh-agent authentication, but no usernames succeeded: 'git'`. That
setting makes Cargo run the `git` executable itself, so the build environment
must hold `git` and `openssh`. A hermetic build environment without them fails
outright. A developer machine can appear to work, because the user profile
supplies both programs there. The dependency URL must use the
`ssh://git@github.com/OWNER/REPO.git` form. The scp-style address
`git@github.com:OWNER/REPO.git` is not a URL, so Cargo rejects it.

## Public Examples

Every public feature API has one dedicated, hermetic example. Module rustdoc
links directly to its owning example. Continuous integration runs
`scripts/run-required-examples.sh` on macOS and Linux. The script reads the
list below, so this document is the single source for required examples. One
combined example does not replace a feature example.

The required examples are:

- `crates/kvim-core/examples/edit_paged_text.rs`
- `crates/kvim-core/examples/edit_with_undo.rs`
- `crates/kvim-core/examples/merge_outside_change.rs`
- `crates/kvim-settings/examples/realize_settings.rs`
- `crates/kvim-editor/examples/yank_and_paste.rs`
- `crates/kvim-path/examples/confine_worktree_paths.rs`
- `crates/kvim-fuzzy/examples/rank_candidates.rs`
- `crates/kvim-input/examples/edited_line.rs`
- `crates/kvim-keymap/examples/dispatch_keys.rs`
- `crates/kvim-syntax/examples/highlight.rs`
- `crates/kvim-syntax/examples/line_colors.rs`
- `crates/kvim-lsp/examples/lsp_diagnostics.rs`
- `crates/kvim-lsp/examples/custom_lsp_transport.rs`
- `crates/kvim-language/examples/headless_diagnostics.rs`
- `crates/kvim-language/examples/visible_line_colors.rs`
- `crates/kvim-embed/examples/confirmation_dialog.rs`
- `crates/kvim-embed/examples/host_owned_chrome.rs`
- `crates/kvim-embed/examples/host_sidebar.rs`
- `crates/kvim-embed/examples/in_memory_editor.rs`
- `crates/kvim-embed/examples/large_file.rs`
- `crates/kvim-embed/examples/merged_leader.rs`
- `crates/kvim-embed/examples/report_source_change.rs`
- `crates/kvim-embed/examples/source_presentation.rs`
- `crates/kvim-embed/examples/unified_command_line.rs`
- `crates/kvim-embed/examples/worktree_editor.rs`
- `crates/kvim-ui/examples/composer.rs`
- `crates/kvim-ui/examples/confirmation_dialog.rs`
- `crates/kvim-ui/examples/line_input.rs`
- `crates/kvim-ui/examples/selector.rs`
- `crates/kvim-ui/examples/sidebar.rs`
- `crates/kvim-ui/examples/split_windows.rs`
- `crates/kvim-ui/examples/tab_strip.rs`
- `crates/kvim-ui/examples/chrome_band.rs`
- `crates/kvim-ui/examples/which_key.rs`
- `crates/kvim-tui/examples/completion_menu.rs`
- `crates/kvim-workspace/examples/index_large_file.rs`
- `crates/kvim-workspace/examples/save_large_file.rs`

Each example demonstrates one feature and its minimum setup. Supporting public
types use their owning feature example. Internal helpers do not require another
example.

The LSP example starts itself as a deterministic fixture server. The headless
language example uses an injected in-memory launcher. It runs two exact
revisions through one warm grammar-free project. A UI example renders into a
test buffer, or prints the state that it drives when the feature
paints no cell. The in-memory editor example uses no temporary worktree.
Worktree editor, composition, chrome, sidebar, source-change report, and
source-presentation examples use temporary worktrees.

No example requires a user-installed server, network access, terminal ownership,
or this repository as input.

`crates/kvim/tests/repository_policy.rs` enforces this policy. It checks that
every public feature module names an example file that exists. It checks that no
other example replaces a feature example. It checks that every example link of
the published documentation resolves. [`architecture.md`](architecture.md) names
the complete set of release gates.
