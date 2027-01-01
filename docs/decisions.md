# Decision Ledger

This file records each decision that the user made, with its reason and history.
Entry IDs are stable. Never renumber or delete an entry.

Statuses: `Accepted`, `Rejected`, `Superseded`, `Deferred follow-up`.

## Input

**D-001 - Close keys close the focused window**
- Status: Accepted
- Decision: `Space q`, `Ctrl-Q`, and `Space wq` close only the focused window, as
  `:q` and `:wq` do. They do not remove the buffer from the other windows.
  `Space x` still unloads the buffer. The user's Neovim configuration is the
  reference, and kvim matches its buffer and window keys closely.
- Alternatives considered: Keep `Space q` and `Ctrl-Q` as a buffer close.
- Rationale: "when i have 2 splits open and i press space+q i expect the split to close,
  not the buffer to unload in both splits". The user also said: "we should match the
  bindings of my nvim config closely".
- Consequences/constraints: In the file-tree sidebar, the same keys hide the
  sidebar, because the sidebar owns `CloseWindow`. `Command::CloseBuffer` has
  no key.
- Owning architecture section: [Files And Buffers](input-actions.md#files-and-buffers)
- Amendment (2026-11-19, user): `Space x` copies `:bd`: it unloads the buffer,
  closes the other windows that show it, and the focused window shows another
  buffer. User: "can we copy these bindings exactly (also space x)?"
- Amendment (2026-11-19, user): After `Space x`, the window shows the most
  recently used other buffer, as Neovim's `:bd` shows the alternate buffer. User
  chose "Match Neovim" when asked.

**D-002 - A wheel event does not cancel a drag selection**
- Status: Accepted
- Decision: A mouse wheel event scrolls the window and keeps the active drag, in
  the terminal editor and in the embedded editor. Later drag events keep
  extending the selection.
- Alternatives considered: Cancel the drag on a wheel event (the previous
  behavior).
- Rationale: The user reported a bug. The user said: "when i drag the mouse to select
  text and i scroll the selection hangs and wont select anything anymore."
- Consequences/constraints: Key, paste, resize, release, a lost target, and an
  overlay change still cancel the drag.
- Owning architecture section: [Pointer input](input-actions.md)

**D-007 - The user's Neovim behavior is the reference for editor behavior**
- Status: Accepted
- Decision: A choice about editor behavior follows the most Neovim-like way, based
  on the user's Neovim configuration.
- Alternatives considered: None recorded.
- Rationale: "the idea of this project was to replicate my muscle memory motions
  closely".
- Consequences/constraints: This rule extends D-001, which names the same
  reference for buffer and window keys. A recorded decision that differs from
  Neovim stays binding until the user changes it.
- Owning architecture section: [Input And Actions](input-actions.md)
- Amendment (2026-12-25, user): The Fable model decides most of these choices from
  Neovim and the user's configuration. The user rules only where a ruling is
  necessary. User: "Unless there's something I need to rule fable can decide most
  of it".

**D-017 - Input waits for a paste that reads the clipboard**
- Status: Accepted
- Decision: While a paste waits for the system clipboard, kvim holds at most 4,096 key
  presses in order. It runs them after the paste. It ignores further keys and shows a
  message.
- Alternatives considered: 1,024 key presses.
- Rationale: Neovim blocks while it reads the clipboard, so a later key always acts after
  the paste (D-007). The Linux terminal input buffer holds 4,096 bytes. A held key gives
  a few hundred key presses in the 10 seconds after which kvim stops the clipboard
  program. On 2026-12-25 the user chose "4,096 key presses".
- Consequences/constraints: The paste lands at the cursor and in the buffer of the key
  press. A failed clipboard read also releases the held keys.
- Amendment (2026-12-25, user): Input also waits, with the same bound. It waits while a
  file that the user opened loads. It also waits while a save that closes a window runs.
  A plain save makes no input wait. The user chose "Yes, keys wait" and knows that a slow
  formatter can hold the keys for up to 10 seconds after `:wq`.
- Amendment (2026-12-26, user): The wait after `:wq` can take about 40 seconds while a
  language server starts. The user chose "Wait", so the file is always formatted. The user
  approved the message "the file operation is not finished; kvim ignores further keys until
  it ends".
- Amendment (2026-12-27, Fable): The bound is 16,380 held inputs, the typeahead of Neovim
  (4 * 0xfff). One input is at least one byte, so kvim never holds less than Neovim. The
  Linux and macOS terminal buffers no longer set the value. The held pastes and literals
  also stay within the byte limit of one file in total. More text than one buffer holds
  can never land. A paste over that sum is ignored with the same message. The messages
  stay as approved.
- Owning architecture section: [Held Input](input-actions.md#held-input)

## Files

**D-003 - A quit refuses while any open buffer holds unsaved changes**
- Status: Accepted
- Decision: The close of the last window refuses while any open buffer holds unsaved
  changes, visible or hidden. kvim stays open. It shows a message that names the first
  unsaved file. The user saves or discards the changes, and then quits again.
- Alternatives considered: Ask one question that lists every unsaved file (the
  recommended option). Ask one question for each file.
- Rationale: The previous close asked for the visible buffer only, so a quit lost
  the changes of a hidden buffer without a warning. On 2026-12-25 the user chose
  "Refuse, like Vim".
- Consequences/constraints: `:q`, `Space q`, and `Ctrl-Q` share this rule. The
  quit confirmation for the visible buffer goes away. The user must approve the
  exact message text before it ships.
- Owning architecture section: [Saving](files.md#saving)

**D-004 - A forced quit discards the visible buffer and asks for hidden ones**
- Status: Superseded by D-008
- Decision: `:q!` on the last window discards the unsaved changes of the visible
  buffer without a question. If hidden buffers also hold unsaved changes, kvim
  asks once and lists them.
- Alternatives considered: Discard the changes of every open buffer at once.
- Rationale: A user can forget a hidden buffer. On 2026-12-25 the user chose
  "Discard visible, ask rest".
- Consequences/constraints: The answer applies to the listed buffers only. The
  user must approve the exact question text before it ships.
- Owning architecture section: [Saving](files.md#saving)

**D-005 - An open asks what to do with a recovery record**
- Status: Accepted
- Decision: When kvim opens a file that has a valid recovery record, a dialog
  offers Restore (`r`), Discard (`d`), and Later (`l`). The dialog text is
  "Unsaved changes from an earlier session were found for a.txt", with the real
  file name. The record stays safe until the user decides.
- Alternatives considered: Restore automatically. Show a message that names a
  `:recover` command.
- Rationale: The standalone editor wrote recovery records but had no way to
  restore them, and the next edit replaced the record. On 2026-12-25 the user
  chose "Ask when it opens".
- Consequences/constraints: No checkpoint replaces an undecided record. This rule
  also holds after the answer Later.
- Amendment (2026-12-25, user): The texts of the dialog and its messages in
  `docs/neovim-parity.md` are approved ("Yes, use them"). The dialog also offers Restore
  when the file changed on disk or is gone, and it then shows a warning. `:recover` opens
  the dialog again for the focused buffer.
- Amendment (2026-12-26, user): The user saw the dialog screens and the new texts, and
  told the agent to continue. The question after a Discard counts on ("Record 2 of 2,
  newest first"). A failed Restore or Discard shows a message that names `:logs`. kvim
  ignores a key that it read before it drew the question.
- Amendment (2026-12-27, user): In a window that is too small, the question stays open and
  kvim shows `window too small`. This replaces the message that named `:recover`. The same
  rule holds for each question.
- Owning architecture section: [Open And Lifecycle](files.md#open-and-lifecycle)

**D-006 - `:w!` overwrites a file that changed on disk**
- Status: Superseded by D-009
- Decision: `:w` keeps its refusal when the file changed on disk, and its message
  names `:w!`. `:w!` overwrites the version on disk.
- Alternatives considered: Ask on `:w`. Offer both the question and `:w!`.
- Rationale: The only way out was `:e!`, which discards the edits. On 2026-12-25
  the user chose "Add `:w!`".
- Consequences/constraints: `:w!` replaces the content that is on disk at the time
  of the save. The user must approve the exact message text before it ships.
- Owning architecture section: [External Change Detection](files.md#external-change-detection)

**D-008 - `:q!` follows Neovim**
- Status: Accepted
- Decision: `:q!` on the last window discards the changes of the visible buffer. If
  another buffer holds unsaved changes, kvim refuses to quit and shows that buffer.
  A second `:q!` discards that buffer in the same way. `:qa!` quits at once and
  discards every change.
- Alternatives considered: Ask one question that lists the hidden buffers (D-004).
- Rationale: On 2026-12-25 the user chose "Exactly like Neovim" when asked again
  with the Neovim behavior in view.
- Consequences/constraints: kvim gets `:qa` and `:qa!`. The refusal of D-003 also
  shows the unsaved buffer, as Neovim does.
- Owning architecture section: [Saving](files.md#saving)

**D-009 - `:w` asks before it overwrites a file that changed on disk**
- Status: Accepted
- Decision: Plain `:w` asks the user to confirm with `y` or `n`. Only `y` overwrites
  the version on disk. `:w!` overwrites without a question.
- Alternatives considered: Refuse plain `:w` and name `:w!` (D-006).
- Rationale: On 2026-12-25 the user chose "Ask, like Neovim" when asked again with
  the Neovim behavior in view.
- Consequences/constraints: The question applies to an external change only.
- Owning architecture section: [External Change Detection](files.md#external-change-detection)

**D-010 - A link can open a file outside the workspace**
- Status: Accepted
- Decision: kvim opens a link whose target is outside the workspace, and it shows the
  real path. Delete, rename, and move act on the link itself.
- Alternatives considered: Open the target read-only. Refuse the link.
- Rationale: On 2026-12-25 the user chose "Open, show real path". Neovim opens such
  links too.
- Consequences/constraints: An untrusted project can point a link at a private file.
  The visible real path is the protection.
- Owning architecture section: [Worktree Paths](files.md#worktree-paths)

**D-018 - One file can have up to eight recovery records**
- Status: Accepted
- Decision: Each editor session writes its own record. One file has at most 8 records. When
  all are in use, kvim warns that new edits have no crash protection.
- Alternatives considered: 4 records. One record, with a forced choice before the first
  edit after Later.
- Rationale: With one record, the answer Later leaves new edits without protection, and two
  kvim processes replace each other's record. Neovim keeps several swap files. Ordinary use
  needs 1 to 3 records. At 4 MiB each, 8 records need at most 32 MiB for one file. On
  2026-12-25 the user chose "Up to 8 per file".
- Consequences/constraints: Existing records stay valid as the first record. The record
  format does not change. A save, `:q!`, and `:e!` delete the record of the session only.
- Amendment (2026-12-27, Fable): One file has at most 588 records, the number of swap
  names that Neovim tries for one file. The name index is a `u16`, and a scan lists the
  directory once instead of probing each name. The warning text stays. The number
  changes: "{name} holds 588 recovery records; new edits have no crash protection until
  you restore or discard one with :recover".
- Owning architecture section: [Unsaved-Edit Recovery](files.md#unsaved-edit-recovery)

**D-019 - A lock file marks the recovery record of a running editor**
- Status: Accepted
- Decision: An editor holds an operating-system lock on a file beside its record. A locked
  record belongs to a running editor, so kvim shows a message and no dialog.
- Alternatives considered: The process number, the start time, and the boot identity inside
  the record.
- Rationale: The system releases a lock at the end of the process and at a restart, so the
  mark cannot become stale. It needs no change of the record format. On 2026-12-25 the user
  chose "Lock file".
- Consequences/constraints: Restore and Discard take the lock first and refuse without it.
  On a file system without locks, kvim asks for each record and never deletes one silently.
- Owning architecture section: [Unsaved-Edit Recovery](files.md#unsaved-edit-recovery)

**D-020 - kvim merges an outside change with unsaved lines**
- Status: Accepted
- Decision: When another program changes a file that holds unsaved edits, kvim merges both
  versions. It applies the outside change as one undo step, so `u` undoes it. It shows a
  conflict only where both changed the same lines.
- Alternatives considered: Always ask, as Neovim does.
- Rationale: Agents of Maschine work beside the user, so a question for each change would
  come often. On 2026-12-26 the user chose "Merge both".
- Consequences/constraints: The rule needs its own design, and the user sees that design
  before the implementation. Until then, the present reload rule stays.
- Amendment (2026-12-31, user): The design is part of `docs/changes.md`, and the user
  approved it (D-045).
- Owning architecture section: [Reload](files.md#reload)

**D-026 - Large files work as in Sublime Text**
- Status: Accepted
- Decision: Support for large files follows directly after the audit fixes. Sublime Text is
  the model.
- Alternatives considered: Keep the 4 MiB bound until the end of the other plans.
- Rationale: On 2026-12-26 the user said: "I think we should also have large file support
  as a close follow up similar to sublime".
- Consequences/constraints: The plan "Remove the remaining limits" (D-022) owns this work.
  The user sees its design before the implementation: how a large file opens while it still
  loads, and which features change for it.
- Amendment (2026-12-26, user): Large files get their own syntax highlighting. The user
  said: "His however requires custom syntax highlighting (there's a crate we can use for
  large / partial files that's based on sublimed regexws)". The crate is probably
  `syntect`; the design confirms it with the user.
- Amendment (2026-12-27, user): kvim keeps both engines. Tree-sitter colors the smaller
  files, and `syntect` colors the large files and the files that still load. The design
  names the rule that picks the engine.
- Amendment (2026-12-27, user): kvim does not load a very large file completely. It reads
  the parts that it shows or searches, and the edits lie over the unchanged file. The
  design chooses between a memory map and paged reads. A memory map ends kvim with SIGBUS
  when another program shortens the file. Follow mode watches exactly such changes. So
  the design must exclude that failure. The size above which a file counts as large needs
  an anchor (D-022). The user said:
  - "for very large files we should not load the complete file but rather stream it (mem
    mapped file maybe) like sublime did."
- Amendment (2026-12-31, user): The streaming path has no size cap. It handles files of
  tens and hundreds of GiB, and the disk bounds the size, not the memory. This replaces
  the words "files up to 2 GiB" of the earlier plans. A remaining hard limit names its
  technical reason. The user said:
  - "We should handle much bigger datasets with sublimes streaming approach".
- Amendment (2026-12-31, user): One threshold separates the two paths. A file below it
  loads completely, as before, and Tree-sitter colors it. A file above it uses the
  streaming path, and `syntect` colors it. The user named "128 megs or something" and
  asked for a better value with an anchor in the real world (D-022). The design round
  proposes the value, and the user chooses it.
- Amendment (2026-12-31, user): The threshold is 20 MiB, not 128 MiB (D-046).
- Owning architecture section: [Large Files](large-files.md)

**D-046 - The design of large files**
- Status: Accepted
- Decision: `docs/large-files.md` is the approved design. The user took these answers:
  - The threshold is 20 MiB. Its anchor is the large-file threshold of VS Code (D-022).
    A measurement confirms it: the syntax tree of a 22 MiB file needs 642 MiB.
  - The storage is fixed at the open. The colors and the language servers follow the
    present size of the buffer, in both directions.
  - A large file gets no language server. The notice at the open says so.
  - A jump behind the loaded part waits with the progress notice, and `Ctrl-C` stops it.
  - kvim stores the page index in the state directory for the next open.
  - `deny.toml` gets one named exception for `bincode` 1.3.3 (RUSTSEC-2025-0141). It
    enters with `syntect` and ends with the next `syntect` release (D-011).
  - A language without a `syntect` syntax shows plain text in a large file.
  - kvim accepts the syntax files of Sublime Text. The dependency ledger records their
    license text, which is no license of the D-011 list.
  - The valid part of a large file that is not UTF-8 opens read-only.
  - A save of a large file needs free space of the file size. No save in place for
    changed pages exists.
  - `syntect` colors a whole file after 1 second without Tree-sitter colors.
  - Large files come first, then lists and floats, in one plan with one closeout.
- Alternatives considered: A threshold of 50 MiB or 128 MiB. A memory map. A view of the
  file end before its line numbers exist. A line engine of kvim's own.
- Rationale: On 2026-12-31 the user approved the design and took each recommended
  answer. The storage reads pages with plain positioned reads, so a shortened file ends
  no process (D-026). Sublime Text loads the whole file, so kvim takes its behavior
  during the load and its line engine, and not its storage.
- Consequences/constraints: Each text read of `kvim-core` can report text that is not in
  memory. `files.max_file_bytes` and the error `TooLarge` end for a host.
  `syntect` 5.3.0 passed the D-011 review with the one exception above.
- Amendment (2027-01-01, orchestrator): A recovery record of a whole file starts with
  the complete text of its first checkpoint. Each later checkpoint appends only its
  change. So Restore rebuilds the text without the file and works for each status, as
  D-012 says. A record of a large file holds no text. Each change carries its replaced
  text, and Restore over a changed file merges the changes as follow mode does. A change
  whose replaced text no longer matches becomes a conflict range that keeps the user's
  lines. Only a large file whose file is gone refuses Restore, with a typed refusal.
- Owning architecture section: [Large Files](large-files.md)

**D-027 - kvim opens and saves every file that the user names**
- Status: Accepted
- Decision: `:e` and `:w` accept each path that the user can access, also outside the
  workspace. Such a file has undo, crash recovery, and the checks for outside changes.
- Alternatives considered: Open an outside file through a link only (D-010).
- Rationale: Neovim has no such border (D-007). On 2026-12-26 the user chose "Yes, any
  file".
- Consequences/constraints: The file tree, the search, and the Git marks stay inside the
  workspace. A file operation of the tree stays inside it too. A host that embeds kvim can
  keep the border.
- Owning architecture section: [Worktree Paths](files.md#worktree-paths)

## Dependencies

**D-011 - Supply-chain policy**
- Status: Accepted
- Decision: The project uses these rules:
  - A new release waits 14 days before adoption. A security fix does not wait.
  - The check fails on vulnerable, unsound, unmaintained, and yanked crates, also
    when they are indirect.
  - The allowed licenses are MIT, Apache-2.0, ISC, CC0-1.0, Unicode-3.0, Zlib, and
    BSL-1.0.
  - The permitted duplicates are `io-lifetimes` 2 and `syn` 2.
  - `smallvec` stays at 1.15.2 until a review of 1.16.
  - Every workspace crate sets `publish = false`.
  - A daily job checks for new advisories. Dependabot alerts are the second path.
- Alternatives considered: Warn on unmaintained crates only. Change nothing yet.
- Rationale: The lock file held ten advisories and four yanked releases, and no check
  existed. On 2026-12-25 the user chose "Approve all".
- Consequences/constraints: The update moves ratatui to 0.30. A host that embeds kvim
  must move with it. The macOS jobs must pass before the merge.
- Owning architecture section: [Dependency Ledger](architecture.md#dependency-ledger)

**D-033 - `kvim-syntax` runs the highlight query itself**
- Status: Accepted
- Decision: `kvim-syntax` walks the captures of the highlight query over a syntax tree
  with its own code. `SyntaxHighlighter::highlight_tree` accepts a tree that the caller
  parsed. `tree-sitter-highlight` stays as a development dependency, and a test compares
  both walks for each bundled grammar.
- Alternatives considered: Keep `tree-sitter-highlight`, which parses the text again for
  each request and cannot take a tree. Patch that crate, which adds an owned copy of an
  outside crate.
- Rationale: One analysis parsed its text three times, so the incremental parse saved
  nothing (LANG-15). The walk is about 150 lines, because no bundled grammar has an
  injection query or a local-variable query. Fable decided this by the amendment of D-022
  of 2026-12-27.
- Consequences/constraints: The public interface of `kvim-syntax` gets one new function,
  and nothing changes for a present caller. A grammar that needs injections or local
  variables needs that part of the walk first. The fields `injections_query` and
  `locals_query` of `Grammar` stay, and the walk ignores them.
- Owning architecture section: [Syntax Highlighting](language-services.md#syntax-highlighting)

**D-016 - The quit messages, and long messages wrap**
- Status: Accepted
- Decision: The four texts for a refused quit in `docs/neovim-parity.md` are approved. A
  message that is wider than the screen continues on more rows.
- Alternatives considered: Shorter texts. Accept that kvim cuts a long message.
- Rationale: In a narrow window the cut text does not show how to quit. On 2026-12-25 the
  user saw the captures and chose "Keep texts, wrap long ones".
- Consequences/constraints: Until the wrap exists, a narrow window cuts the texts.
- Owning architecture section: [Message Texts](neovim-parity.md#message-texts)

## Embedding

**D-012 - The embedding interface stays supported and can change**
- Status: Accepted
- Decision: Other applications can still embed kvim, and the consumer fixtures stay
  tested. The interface can change when a change makes the code cleaner.
- Alternatives considered: Keep the interface strictly stable. Drop the interface.
- Rationale: On 2026-12-25 the user chose "Keep it, allow breaks". The main goal is an
  editor that replicates Neovim (D-007).
- Consequences/constraints: Each break has a short migration note.
- Owning architecture section: [External Consumption](architecture.md#external-consumption)

## Git

**D-013 - Git filters never run**
- Status: Accepted
- Decision: kvim turns off every Git filter program. A file that uses a filter shows as
  "not checked" and not as modified.
- Alternatives considered: Show such files as modified. Ask once for each project and
  keep a trust list.
- Rationale: A filter in the configuration of an untrusted project ran a command when
  kvim opened the folder. On 2026-12-25 the user chose "Off, mark as unknown".
- Consequences/constraints: Files in Git Large File Storage show no change state.
- Owning architecture section: [Git](git.md)
- Amendment (2026-12-26, user): The file tree shows the mark `?` in the muted color. The
  review shows the row `name … not checked` with the same mark.

**D-030 - The diff view leaves kvim completely**
- Status: Accepted
- Decision: kvim deletes the full-screen diff view of `Space g g` and the public review
  code of `kvim-embed`, `kvim-tui`, and `kvim-workspace`. The Git colors of the file tree
  stay.
- Alternatives considered: Delete it after the follow mode exists. Move it to its own
  package or its own program. Redesign it.
- Rationale: The view is a separate mode inside the editor that takes every key. On
  2026-12-27 the user said: "I don't really use it and if so I'd prefer it to be a
  seperate tool". The user also said that the one host that uses it "is dead". The user
  chose "Delete completely".
- Consequences/constraints: kvim has no diff until the follow mode exists. That mode can
  show each change since the last commit in the normal windows. The old code stays in the
  Git history.
- Owning architecture section: [Git](git.md)

**D-031 - The order of the work after the audit fixes**
- Status: Accepted
- Decision: The audit fixes come first, then the plan for large files, then follow mode.
  The Maschine integration waits until these three are done.
- Alternatives considered: Start the Maschine integration before follow mode.
- Rationale: On 2026-12-27 the user said: "i'd be happy to get 1-3 done and then we can
  think about maschine again."
- Consequences/constraints: Follow mode gets its own plan. Fable leads its design round,
  and the user approves the design before the implementation.
- Amendment (2026-12-31, user): Follow mode comes before the plan for large files. The
  order is: the audit fixes, follow mode, large files, and then Maschine. This also
  replaces the words "directly after the audit fixes" of D-026. The user said:
  - "after that is done i want you to build the follow mode (sublime mode will be after
    that)".
- Owning architecture section: none; the plans own the order.

**D-045 - The design of follow mode and of the change marks**
- Status: Accepted
- Decision: `docs/changes.md` is the approved design. The user took these answers:
  - Follow covers every file of the workspace that no ignore rule names. It opens a file
    that no buffer holds.
  - The window that held the focus at the key follows. Other windows never move.
  - `Space gf` turns follow on and off. A cursor move or an edit of the user in the
    follow window pauses it, and only `Space gf` resumes.
  - A change is seen when the cursor of the user reached one of its lines, or by
    `Space gx`.
  - The highlights of outside changes exist without follow. Follow is off at the start.
  - The base of the commit marks is `HEAD`.
  - The commit marks always show as colors of the line numbers. A setting turns them off.
  - A merge conflict keeps the lines of the user with a conflict color. kvim writes no
    conflict markers.
  - `Space gu` brings back the previous text of one change.
  - Follow opens files in one preview buffer.
  - The keys are `Space gf`, `]c`, `[c`, `Space gc`, `Space gp`, `Space gu`, and
    `Space gx`.
  - The newest change always wins in the follow window. No minimum time for one file
    exists.
- Alternatives considered: The design draft names one or two alternatives for each answer,
  in `plans/002-follow-mode-design.md`.
- Rationale: On 2026-12-31 the user approved the design and took each recommended answer.
  The design uses no timer and no limit without an anchor (D-022).
- Consequences/constraints: The design includes the merge of D-020. The line difference
  uses the `similar` crate (D-011). `imara-diff` failed the review, because it needs a
  second version of `hashbrown`. `emphasize_source_change` of the facade ends when
  `report_source_change` exists (D-012).
- Owning architecture section: [Changes And Follow Mode](changes.md)

**D-025 - kvim reads each submodule with the same protection**
- Status: Accepted
- Decision: kvim reads each submodule with its own guarded Git read, so an uncommitted
  change inside a submodule shows as modified.
- Alternatives considered: Never look inside a submodule and always show `?`. Let Git
  enter the submodules with all their filters overridden.
- Rationale: A submodule has its own configuration, which can name a program. On
  2026-12-26 the user chose "Check them safely".
- Consequences/constraints: Git itself never enters a submodule. Until the guarded read
  exists, a submodule with an unchanged commit shows `?`.
- Owning architecture section: [Git](git.md#no-submodule)

## Language Services

**D-028 - kvim says when a language server cannot answer yet or is missing**
- Status: Accepted
- Decision: A hover or a definition that finds nothing while its server loads shows
  `the language server is still loading`. A save whose formatting server is not installed
  shows the message of a missing formatter program.
- Alternatives considered: Show the same texts as for a real empty answer, and only
  `written` for the save, as Neovim does.
- Rationale: The texts of Neovim look as if nothing was missing. On 2026-12-27 the user
  chose "Yes, use it" and "Yes, tell me". This differs from D-007.
- Consequences/constraints: Only a server that reports its status can show the first text,
  at present mainly `rust-analyzer`.
- Owning architecture section:
  [The Load State Of One Server](language-services.md#the-load-state-of-one-server)

**D-029 - kvim shows the wait for a language server and names old findings**
- Status: Accepted
- Decision: A hover or a definition that waits for 1 second shows
  `waiting for <server>; Ctrl-C stops waiting`. After `Ctrl-C` the message is
  `stopped waiting for <server>`. The statusline shows `diag:old` while the findings
  describe an older text and the server owes a report for 1 second.
- Alternatives considered: Show nothing, as Neovim does.
- Rationale: These requests have no deadline (D-023), so a silent wait has no visible
  end. On 2026-12-27 the user chose "Use these" and "Yes, diag:old". This differs from
  D-007.
- Consequences/constraints: A server that only publishes by itself owes no report, so it
  never causes `diag:old`.
- Owning architecture section: [Language Services](language-services.md)

## Process

**D-014 - Plans are committed project records**
- Status: Accepted
- Decision: The files under `plans/` enter Git with the change that they belong to.
- Alternatives considered: Keep plans as local files, as the earlier project rule said.
- Rationale: The global rules and the project rule disagreed. On 2026-12-25 the user
  chose "Follow the newer rules".
- Consequences/constraints: `AGENTS.md` must state this rule. The user sees that edit
  before it is made.
- Owning architecture section: none; `AGENTS.md` owns the workflow rules.

**D-021 - The normal tests run 40 rounds of the random session test**
- Status: Accepted
- Decision: The normal test run executes 40 of the 600 rounds of the random session test.
  The complete run stays available by hand.
- Alternatives considered: Run the test only by hand.
- Rationale: 40 rounds take about 30 seconds in a debug build, and the complete run takes
  about 7 minutes. On 2026-12-26 the user chose "40 of 600 rounds".
- Consequences/constraints: The seeds are fixed, so a failure is reproducible.
- Amendment (2026-12-27, Fable): The reason is now the states, not the run time (D-022).
  The 40 fixed seeds reach every state that the test lists, and `run_seeds` asserts it.
- Owning architecture section: none; the test file states the rule.

**D-022 - A limit never rests on a measurement of one machine**
- Status: Accepted
- Decision: Each limit has an anchor that is real and that does not depend on a specific
  machine or setup. A measurement on a machine is no anchor.
- Alternatives considered: A measured value with a margin, as the limit audit of
  2026-12-25 proposed for many limits.
- Rationale: On 2026-12-26 the user said: "Regarding kvim limits, a measurement
  on the machine does not count. All limits need to be anchored to something real that's
  not tied to a specific machine or setup".
- Consequences/constraints: Each constant names its anchor. A time, a memory size, or a
  file count that was read on one machine can show that a limit is wrong. It cannot
  justify the value. When no anchor exists, first look for a design without the limit.
  The reasons of D-017, D-018, and D-021 need a check against this rule.
- Amendment (2026-12-26, user): Fable chooses the limits of kvim, as in D-007. A limit
  with such an anchor needs no question to the user. A limit without an anchor still
  needs the user. The user said:
  - "The limits can be chosen by consulting fable and the rule is clear, no need to
    consult me on those limits if they are anchored".
- Amendment (2026-12-26, user): Some limits can go away only after a large design change,
  for example the 4 MiB file limit. These changes get their own plan after the audit fixes.
  Until then the present value stays, and a comment marks it as temporary. No new value
  without an anchor enters the code. The user chose "Own plan afterwards".
- Amendment (2026-12-27, user): A limit without an anchor goes away. Fable decides each
  limit and each design question. The user rules only on high-level product questions.
- Owning architecture section: none; the constants and the tables in `docs/` state the
  anchors.

**D-023 - `Ctrl-C` stops slow work, and time limits go away**
- Status: Accepted
- Decision: Background work runs until it finishes, until the user presses `Ctrl-C`, or
  until a newer request replaces it. After 1 second kvim shows what it waits for. A read of
  the clipboard keeps its 10 seconds.
- Alternatives considered: Keep the time limits, although they have no anchor.
- Rationale: No anchor exists for the present deadlines (D-022). Neovim lets the user stop
  slow work with `Ctrl-C`. The clipboard code of Neovim for terminals waits for 10 seconds.
  On 2026-12-26 the user chose "Ctrl-C instead".
- Consequences/constraints: This changes the rule in `AGENTS.md` that each background
  request has a deadline. `Ctrl-C` never waits behind held input, and it drops the held
  input. The present deadlines stay until the code has this way out. This replaces the
  waits of 10 and 40 seconds in D-017.
- Owning architecture section: [Responsiveness](responsiveness.md)

**D-024 - `Ctrl-C` quits kvim during a save that does not end**
- Status: Accepted
- Decision: When a quit waits for a save that does not end, `Ctrl-C` quits at once.
- Alternatives considered: Keep waiting, so that the user must stop kvim from another
  terminal.
- Rationale: A save on a network drive that does not answer can wait without an end. On
  2026-12-26 the user chose "Quit at once".
- Consequences/constraints: The last save can be missing. A normal save replaces the file
  by a rename, so the old file stays complete. Some saves write in place, for example of a
  file with hard links, so kvim prints the path of the backup copy at its exit.
- Amendment (2026-12-26, user): kvim exits with a failure status when a save is unconfirmed
  or was given up. The user chose "Report failure", so that for example `git commit` stops.
- Amendment (2026-12-27, user): The report and the failure status also cover these file
  tree operations without a confirmed result: create, delete, rename, copy, and move. The
  user chose "Yes, tell me".
- Owning architecture section: [Responsiveness](responsiveness.md)

**D-032 - A panic of a worker restores the terminal, and the running editor sets it up again**
- Status: Accepted
- Decision: The panic hook restores the terminal for a panic of each thread and reports
  the restore to the event loop. A loop that still runs applies the setup steps again and
  draws a complete frame. The editor does not end.
- Alternatives considered: End the editor in an orderly way after a worker panic. Restore
  only for the thread that owns the terminal.
- Rationale: On macOS a panic cannot unwind and aborts the process. So a hook that acts
  only for the owner thread would leave the terminal in raw mode after a worker panic
  there. The hook cannot know whether the process survives. An exit would close windows
  with unsaved text for a failure that the runtime already contains as one failed
  request. Fable decided this by D-022 (amendment of 2026-12-27).
- Consequences/constraints: The panic message is written to the normal screen and is
  visible only after the exit. The failed request reports its failure in the editor.
- Owning architecture section: [Architecture](architecture.md), Release Profile

**D-034 - A process request can keep the first part of an output above its limit**
- Status: Accepted
- Decision: `ProcessRequest::output_overflow` names the rule for a command that writes
  more than its output limit. `Fail` is the default and ends the request with
  `RuntimeError::OutputLimit`. `KeepPrefix` keeps the bytes up to the limit, stops the
  command, and sets `ProcessOutput::truncated`. The search picker uses `KeepPrefix` and
  shows the first matches with a note. `Selector::set_candidates` keeps the selected
  candidate by its host identity, so it needs `R: PartialEq`.
- Alternatives considered: Map the failure to a message and show no row. Raise the
  output limit of the search. Read the output of `rg` as a stream.
- Rationale: A search with many matches showed an empty list and no reason. The first
  matches answer most searches, and the reader narrows the query for the rest. A larger
  limit only moves the failure. The stream is the final design, and the plan "Remove the
  remaining limits" owns it (D-022); this rule holds until then and adds no limit.
- Consequences/constraints: A caller that asks for the first part must drop a last record
  that the limit cut. An exit code of a truncated output is that of a stopped command. A
  selector identity must name the same entry in the old list and in the new one. A host
  that uses list positions as identities places the selection itself, as the picker of
  `kvim-workspace` does.
- Owning architecture section: [Responsiveness](responsiveness.md), Runtime Bounds;
  [Files](files.md), Pickers

**D-035 - The dev shell adopts the mbx build cache, mold, and nextest**
- Status: Accepted
- Decision: The `default` and `ci` shells provide mbx v2.7.1, cargo-nextest, and on
  Linux clang with mold. The dev profile builds dependencies with `opt-level = 1`. CI
  caches the Nix store with `nix-community/cache-nix-action`. nextest runs no doctest,
  so `cargo test --doc` stays a separate step.
- Alternatives considered: Keep plain Cargo. Use sccache.
- Rationale: mbx shares compiler outputs across Git worktrees and CI runs; mold
  shortens links; nextest isolates tests and enforces a kill time.
- Consequences/constraints: `MBX_DISABLE=1` runs plain Cargo. The `msrv` and
  `supply-chain` shells carry no mbx. The mbx `target` symbolic link is untracked,
  because `.gitignore` holds only `/target/`.
- Owning architecture section: [Architecture](architecture.md), Nix And Packaging

**D-036 - CI saves the mbx and Cargo caches only from the default branch**
- Status: Accepted
- Decision: Only `validate` saves, only on a push to the default branch; every other job
  restores. The mbx key is OS, architecture, a hash of `rust-toolchain.toml` and
  `flake.lock`, and a hash of `Cargo.lock`, with the compiler hash as the restore prefix.
  The Cargo entry keys on `Cargo.lock`. `MBX_TARGET_VIEWS=0` keeps Cargo outputs out of
  the cached directory. `mbx gc --max-size 833MB` caps each mbx entry. The cap is half of
  the 10 GB GitHub quota (5 GB) over 6 saved entries (Nix store, mbx, and Cargo on two
  systems). Recompute after the first CI run from `gh cache list`. CI runs in the `ci`
  shell; the `msrv` job has no mbx.
- Alternatives considered: Save from pull requests of the same repository.
- Rationale: Only trusted builds may write a shared cache.
- Consequences/constraints: A poisoned cache can change test results but cannot reach a
  Nix-built release.
- Owning architecture section: [Architecture](architecture.md), Nix And Packaging

**D-037 - Each test has a 60-second kill**
- Status: Accepted
- Decision: `.config/nextest.toml` kills a test after 60 seconds.
- Alternatives considered: No limit; a longer limit.
- Rationale: A person or agent must learn of a hang within one interactive minute. A
  correct test finishes far below this.
- Consequences/constraints: The random session test (D-021) takes about 30 seconds in
  debug and is close to the limit on a slow runner. Raise the limit only with a new
  entry.
- Owning architecture section: [Architecture](architecture.md), Nix And Packaging

**D-038 - A rule that a tool can check runs as a lint or a repository test**
- Status: Accepted
- Decision: `[workspace.lints]` holds the compiler and Clippy rules. Every crate inherits
  them with `[lints] workspace = true`. `missing_docs` and `clippy::absolute_paths` are
  denied. Code under `cfg(test)` and the integration tests allow `absolute_paths`,
  because the rule names production code.
  The tests of `crates/kvim/tests/source_rules.rs` check the rules that no lint can:
  - No plan or slice appears in a document outside the migration notes.
  - Every cited decision and every owning section exists.
  - Unit tests follow the placement rule.
  - A version appears only in `[workspace.dependencies]`.
  - Every crate inherits the lints, and each supported package has an example.
  - The loop and the presentation crates name no blocking API.
  - The pure crates name no clock, environment, file, or process.
  - A documented constant value equals its constant.
  - A named path exists, and each dependency has a ledger entry.
  - The limits without an anchor only shrink, by a baseline of their names.
  - No descriptive sentence of a document has more than 25 words.
  A check that fails on current code reports its offenders and is not weakened.
- Alternatives considered: Keep the rules in `AGENTS.md` alone. Gate with a script in CI.
- Rationale: The audit found that the rules held only where a person remembered them.
  `cargo clippy` and `cargo test` already run on every push, so no new CI step is needed.
- Consequences/constraints: A new crate without `[lints]` fails the test. A new
  rule that a tool can check joins `source_rules.rs` or the lint table.
- Owning architecture section: [Architecture](architecture.md#dependency-ledger)

**D-039 - Session parts own their behavior and return effects to one coordinator**
- Status: Accepted
- Decision: Each part of the `Session` of `kvim-tui` is a unit. A unit is one type under
  `crates/kvim-tui/src/session/` that owns its state and the methods on it. A unit never
  receives `&mut Session`. It receives the sinks (`Sinks`: message line, log, reduction
  outcome, outbox) and the host facts (`Env`). It also receives plain values or one
  context struct of at most six fields. A unit that needs another unit to change state
  returns a bounded list of typed effects. `Session` applies each effect at once, in
  order, inside the same reduction, in one applier function for each effect type.
  `Session` keeps the struct, the construction, the event loop, the key resolution, the
  command routing, the edit transaction, and the buffer close. The file operations, the
  save, the reload, the open, the tree change, and the write queue are one unit. The
  sidebar and the recovery are separate units.
- Alternatives considered: Keep the owned data types of Phase B with all behavior in
  `impl Session`. Return effects for every report, including messages and redraws. Queue
  effects and apply them after the reduction. One unit for files, close, sidebar, and
  recovery together. A command family enum in `kvim-input`.
- Rationale: After Phase B, 458 of 573 functions under `session/` still take the whole
  `Session`, so every test builds a complete session. Messages and redraws have about 170
  call sites and touch three fields, so a passed sink is cheaper than an effect.
  Immediate application keeps the order of today's call stack and keeps all visible state
  under the one event-loop owner. The call graph shows one cycle among the file operations
  and only start calls from the sidebar and queue calls into the recovery. The close
  writes eight fields, so it is coordinator work. The which-key groups of `kvim-input` do
  not match the dispatch families, and `kvim-input` is a supported external package.
- Consequences/constraints: A unit file does not name `Session`. No effect is stored in a
  field or survives a reduction. An effect list holds at most four effects; a fifth is a
  programming error. New unit tests build only the unit. The existing session tests keep
  their expectations and move to `session/glue/`. `Session` keeps every public function
  and signature, so the embedding interface does not change.
- Owning architecture section: [Architecture](architecture.md), State Ownership

## Agent Integration

**D-040 - The facade enums stay exhaustive and carry no `#[non_exhaustive]`**
- Status: Accepted
- Decision: The project owner decided that a published enum of the facade stays
  exhaustive. A new variant is a breaking change, and the compile error tells the host
  that a new behavior exists. An enum that holds a growing vocabulary, such as
  `kvim_input::Command` and `kvim_syntax::SyntaxRole`, keeps `#[non_exhaustive]`.
- Alternatives considered: `#[non_exhaustive]` on every published enum.
- Rationale: The attribute lets a host absorb a new variant into a wildcard arm. That arm
  ships the wrong behavior with no compile error. `Dispatch::Interrupted`
  shows the cost: a host that ignored it would run a command with a stale count.
- Consequences/constraints: A new variant costs a host one match arm, due at the version
  bump that a breaking facade change already requires. The ledger records the decision
  on 2026-12-31; the document stated the rule earlier.
- Owning architecture section: [Architecture](architecture.md#external-consumption)

**D-041 - Windows verification stays outside the first release**
- Status: Accepted
- Decision: The project owner decided that the first release verifies macOS and Linux
  only. Continuous integration runs both. Platform branches stay in the terminal,
  process, filesystem, clipboard, and packaging boundaries.
- Alternatives considered: None recorded.
- Rationale: `architecture.md` states the exclusion and gives no further reason. The owner
  confirmed it on 2026-12-31.
- Consequences/constraints: A Windows build is not a supported target. A later decision
  adds it with its own verification.
- Owning architecture section: [Architecture](architecture.md#nix-and-packaging)

**D-042 - kvim has no ReviewGraph dependency**
- Status: Accepted
- Decision: The project owner decided that kvim has no ReviewGraph application
  dependency. The owner explicitly confirmed the removal of the ReviewGraph review code
  from kvim. The editor imports no ReviewGraph session, command, workspace, or comparison
  state. It publishes domain-neutral crates that ReviewGraph or another host consumes.
- Alternatives considered: None recorded.
- Rationale: kvim mutates text, and ReviewGraph is read-only. Each application keeps its
  own state model and composition policy.
- Consequences/constraints: Adapted ReviewGraph code carries a module document line that
  names its origin. The relationship stays in `reviewgraph-integration.md`.
- Owning architecture section: [ReviewGraph Integration](reviewgraph-integration.md)

**D-043 - A buffer loads at most 4 MiB**
- Status: Accepted
- Decision: The project owner decided that the first release loads a file of at most
  4 MiB. The file limit and the recovery record limit are 4 MiB each. `kvim-core`
  rejects a larger text with a typed error before it builds a buffer.
- Alternatives considered: None recorded.
- Rationale: The rope holds a 4 MiB buffer without trouble, so the bound stays at that
  value. Analysis sources use the same bound.
- Consequences/constraints: The setting accepts a lower value and never a higher one.
  The ledger records the decision on 2026-12-31; the document stated the value earlier.
- Owning architecture section: [Text Model](text-model.md)

**D-044 - A production source file holds about 1,000 lines**
- Status: Accepted
- Decision: The project owner decided that a production source file holds about 1,000
  lines. A file slightly above that stays fine when it is one cohesive unit that makes
  sense from a code point of view. A test checks that no production file passes 1,200
  lines. A baseline file holds the files above that number, and each count may only
  shrink.
- Alternatives considered: None recorded.
- Rationale: `AGENTS.md` asks for production source files "small enough for human
  review". The owner added that a file slightly above the number is fine while it stays
  one cohesive unit.
- Consequences/constraints: The files `*_tests.rs`, `tests.rs`, `test_support.rs`, the
  `tests/` directories, and the `examples/` directories are outside the check. The
  split of each file in the baseline is separate work.
- Owning architecture section: [Architecture](architecture.md#source-files)

**D-015 - kvim takes Maschine as a library and adapts to it**
- Status: Accepted
- Decision: kvim links Maschine as a library. When the two projects need different
  versions, for example of Rust, kvim moves and Maschine does not. The duplicate code
  for language servers and for Tree-sitter stays in both projects for now.
- Alternatives considered: Move Maschine to the Rust version of kvim. Share the
  duplicate code before the integration.
- Rationale: On 2026-12-25 the user said:
  - "I think we should take maschine as a library so if anything we move kvim"
  - "(I know there's duplicate lsp code and treesitter code but we have to live with that
    duplication for now)".
- Consequences/constraints: Maschine needs Rust 1.100.1, so the integration raises the
  Rust version of kvim.
- Owning architecture section: none yet; the integration plan adds it.
- Amendment (2026-12-25, user): The new Rust version also applies to hosts that embed
  kvim. The user said: "embedding kvim can move the rust version, we always want to move
  forward in most projects."
- Amendment (2026-12-25, user): Maschine becomes an optional feature of kvim that is on
  by default, so that a host can opt out. The integration plan defines the feature and
  tests kvim without it. The user said:
  - "Maybe for embedding it would be good to make Maschine an optional (but default
    enabled) feature so users of kvim can opt out".
