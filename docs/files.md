# Files, Buffers, And Workspace

## Ownership

`kvim-workspace` owns generic files, buffers, saving, the file tree, workspace
mutations, pickers, and Git status reads. It owns no host worktree list,
workspace shell, focus policy, or command policy. `kvim-core` owns buffer text. See
[`text-model.md`](text-model.md).

All filesystem work and all external processes run off every host event loop
through bounded runtime services. See
[`responsiveness.md`](responsiveness.md).

## Worktree Paths

Every public file operation starts from one explicit `WorktreeRoot`. This value
is an owned, canonical, absolute directory identity. A
`WorktreeRelativePath` is non-empty, relative, and free of parent traversal.
Public APIs expose no unchecked path constructor.

A `cap-std` capability directory owns access below one root. Existing symbolic
links of a `WorktreeRelativePath` are usable only when their resolved target
remains below that root. A new target resolves through its nearest existing
parent below the root. Tree and picker traversal never crosses the root and never
loops through links.

The file tree and its search stay inside the root. The Git marks stay inside it
too. The file operations of the tree do as well. [Files Outside The
Root](#files-outside-the-root) states how a file command reaches a file beyond
it.

A delete, a rename, and a move act on the last name of a path itself (D-010).
`WorktreeRoot::resolve_entry` resolves the directories above that name and keeps
a link there unresolved, also when its target is missing or lies outside the
root. A link above the last name resolves as every link does, so it cannot move
an operation out of the root. A copy of a link copies the link itself, with its
exact content, wherever its target lies and also without one. A relative content
then resolves from the new place. A link inside a copied directory is copied in
the same way.

Watcher registration reads through the same capability. Only the final
platform watch call receives the canonical absolute path required by `notify`.

Public APIs never inspect or change the process current directory. LSP and Git
children receive the canonical root as their explicit working directory. Two
instances can use the same relative path under different roots without sharing
file identity or state. [`architecture.md`](architecture.md) records the
`cap-std` security purpose.

### Files Outside The Root

`:e <path>`, `:w <path>`, `:wq <path>`, a link, and a definition jump reach every
file that the user names, as in Neovim (D-027). A host of an embedded editor can
keep the border. [`embedding.md`](embedding.md#file-reach) owns that switch.

A file target has one of two kinds:

- A file below the root is the root and its contained path.
- A file outside the root is its real parent directory and its name.

A worker turns a named path into its target. It follows each link as the system
does, so `..` leaves the real directory. A link to a missing target leads to that
target. A path that leads into the root gives a contained file. Therefore every
name of one file gives one buffer. A hard link is a separate file for this rule.

A file outside the root has these rules:

- It opens and saves as a contained file does. The same size bound, file kinds,
  permissions, overwrite questions, backup copy, recovery record, and persistent
  undo apply.
- The window bar and the buffer picker show its real absolute path (D-010), with
  `~` for the home directory. A message that names the path shows it complete.
- A message of a failed `:e` or `:w <path>` shows the path as the user typed it.
- Each operation resolves the path again, and it opens the parent directory anew.
  A path that now leads elsewhere takes no write. A renamed parent directory
  therefore takes no write.
- No watcher observes its directory. [Reload](#reload) states when kvim checks
  it.
- The file tree marks no such file as current, and it carries no Git mark.
- It starts no language server. It joins the session of a running server only
  when a definition answer of that server named it. See
  [`language-services.md`](language-services.md#the-language-server-session).

A tree operation acts on a link itself, also when the link leads outside.

### Standalone Root Selection

The standalone binary selects one root before the editor opens. One session
holds exactly one root, and the capability boundary of that root never moves.

An argument that names an existing directory selects it as the root and opens no
file. A run from inside that directory does the same. A run without an argument
takes the working directory.

An argument that names a file keeps the working directory as the root. The file
resolves below it. A run inside a project keeps that project.

An argument that names a file outside the working directory brings its own root
instead. The binary takes the deepest existing ancestor directory of the
argument. It then walks up from that ancestor for a directory that holds a
`.git` entry and takes the first one. It takes the ancestor itself when the walk
finds none. The walk is lexical, so it reads each ancestor of the path once.

The binary resolves the argument to an absolute path, and removes every `.` and
`..` component, before it reads any directory. It then names the argument as one
relative path below the selected root.

When the last name of the argument is a symbolic link, the binary follows the
link before these rules apply. A link to a file outside the working directory
therefore opens that file, roots the session at the target, and shows the real
path (D-010). A link to a missing target selects that target, and the first
save creates it. The binary follows at most `WORKTREE_SYMLINKS_MAX` links.
Inside a session, a link that leads outside the root opens its target as a file
outside the root. The root never moves.

A missing directory inside the argument ends no run. The editor opens one new
buffer, and a later save reports the missing directory, exactly as it reports
any other refused write. A directory that the binary cannot open as a root ends
the run, and the message names that directory.

## Opening A File

[`large-files.md`](large-files.md#opening-a-large-file) owns the open of a file above the threshold (D-046).

A repository or the user can name a path that is no regular file. A plain open
of a named pipe without a peer waits without an end. Each open of such a path
therefore passes `O_NONBLOCK`, checks the kind on the open descriptor, and then
clears the flag. A later read waits for its data as usual. One function of
`kvim-workspace` owns this rule. It serves the load, the reload, the preview,
the ignore files, the tree copy, the in-place save, and the state files. A
directory, a named pipe, a socket, and a device give a typed refusal. An open
that waits for a network drive is not part of this rule.

## File Operations

One file operation is one request and one result. The visible-state owner builds
the complete request with its validated root, relative path, policy, and buffer
content. The bounded worker service runs the blocking steps. The owner then
applies the typed result as one state transition.

The editor runs one file operation at a time. This rule keeps a result from
reaching a buffer state that a newer operation already replaced. A create,
delete, rename, copy, or move of the file tree is such an operation too.

A file operation that the user asks for waits for the running one, and then
starts (D-017). The running one can be a background check, a write, or a write
of every modified buffer. It can also be a tree change or a file that the host
presents. Each end of it starts the waiting operation: success, failure,
refusal, cancellation, and timeout. A write of every modified buffer ends
completely first. A save that closes a window also waits for the format of an
earlier save, because one format runs at a time. The waiting operation acts on
the target that exists when it starts.

An operation that discards text, closes a buffer or a window, or quits sees the
state after every earlier save that the user asked for. This matches Neovim. It
waits while such a save formats, waits, or writes. The save of each buffer in
this table counts:

| Operation | Saves that it waits for |
|---|---|
| `:e`, `:e!` | the reloaded buffer |
| A close of a window that leaves the editor open | the buffer of that window |
| An unload or a close of a buffer | that buffer |
| `:qa`, `:qa!`, and a close that ends the editor | every buffer |

A close of the file sidebar touches no buffer and waits for nothing. An
operation that no save affects runs at once. After the wait, `:e`, `:q`, and
`:qa` follow their usual rules. A failed save leaves the buffer modified, so
they ask or refuse. `:q!`, `:qa!`, and `:e!` discard. A window or a buffer that
is gone, and a window that shows another buffer, stay as they are.

A save that formatted while another file operation started waits for that
operation and then writes. It is not refused.

### Tree Changes And Saves

A tree change and a save never run at once, also for unrelated paths. A rule
about paths would need the filesystem, which the event loop never reads.

-  A tree change waits for every save that the user asked for before it. It also
  waits for the format of that save and for its question about a changed file.
- A save that the user asks for during a tree change waits for that change, its
  format included. It then writes the path that the buffer holds after it.
- Input waits from the request of a tree change until its result, as for an open
  (D-017). A later key therefore acts on the new entries.
- A tree change that runs cannot be taken back. `Ctrl-C` releases the keys and
  drops the opens, closes, and quits that wait. Its result still reaches the
  tree and the buffers, and a later save still waits for it (D-023).
- A quit that waits for such a save ends the editor at once on `Ctrl-C` (D-024).
- An editor that ends before the result reports the change (see
  [Unconfirmed Saves](#unconfirmed-saves)).

Three operations can wait at most:

-  Input waits for an open, a reload, a close, a quit, a tree change, or a save
  that closes a window. [`input-actions.md`](input-actions.md#held-input) owns
  that wait.
- Two writes. They run first, in their order. One is a plain write. The other is
  a closing save that `Ctrl-C` released, so both requested writes happen.

The user can end the wait with `Ctrl-C`.
[`responsiveness.md`](responsiveness.md#waiting-for-slow-work) owns that rule.
`Ctrl-C` drops an open, a reload, a close, or a quit. It never takes back a
requested save.

Only these requests get the message that one file operation is already running:

- A plain save while a save runs or waits. While a save formats, the message is
  that one save is already running.
- A second open that no held input covers, such as a late definition answer or a
  file sidebar operation of a host, while one waits.

Each request records where it started. A save writes the buffer that the user
named, also when another buffer is active. A loaded file opens in the window that
asked for it, and the focus stays where it is. A window that is gone shows
nothing, and the file loads as a hidden buffer.

A cancelled, timed out, or refused operation changes no buffer only while the
operation has not reached its durable commit point. A filesystem boundary
returns one typed durable outcome:

| Outcome | Meaning |
|---|---|
| `Unchanged` | The operation proved that it changed no durable target. |
| `Committed` | The operation proved its durable target state. |
| `Indeterminate` | The operation cannot prove that its durable target stayed unchanged. |

The durable boundary returns `DurableOutcome<T, E>`. `Unchanged(E)` proves that
no target changed and keeps the causal error. `Committed(T)` proves the new
target state.

`Indeterminate(Indeterminate<E>)` preserves the first operation error, every
recovery failure, and the affected-path set. Its public constructor takes any
collections, because each entry names a path that the operation touched.

Atomic save becomes committed when the directory that holds the renamed file is
synchronized. A failure of that synchronization, or a metadata or readback
failure after the rename, is indeterminate. A write in place becomes
indeterminate when it starts to truncate the file, including empty-content and
synchronization failures. A direct save and a save of a linked file use it.
Temporary cleanup failure also makes the result indeterminate because kvim
cannot prove the staging state was removed.

Workspace mutation staging remains reversible. A failure before any durable
change returns `Unchanged`. A failure after one commit rename, failed rollback,
or cleanup after commit returns `Indeterminate`.

Recovery reports keep every failure, and affected paths keep every path. One
mutation has no path count bound.

An `Indeterminate` outcome retains mandatory event capacity and schedules
bounded reconciliation for every affected path. The editor keeps affected
buffers dirty or externally changed until reconciliation proves agreement with
disk. A failed rename, direct write, cleanup, commit, or rollback must not
report `Unchanged` without that proof. Error reporting preserves the first
failure and every restoration failure.

## Buffer Identity

A buffer has a stable identity that does not change while the buffer is loaded.
Windows, registers, language sessions, diagnostics, and pickers refer to a
buffer by identity, never by path.

A buffer also tracks its current path. A workspace rename or move updates the
path of every affected loaded buffer as part of the same transition. The
identity stays unchanged.

Opening a path that a loaded buffer already owns reuses that buffer. It does not
create a second buffer for the same file. A buffer records its root identity and
canonical target, so two spellings of one file reach one buffer. A path that
matches no loaded buffer needs one file read, and the
completed load compares the resolved target again before publication.

Opening a path that holds no file starts an empty buffer. The first save writes
a new file at that path.

A buffer records its dirty state, and the line ending of its first line. It also
records the file metadata that kvim observed at load time or at the last
successful save. A save writes the buffer text, which ends with a line ending
unless the buffer holds no line. See [`text-model.md`](text-model.md). The
recovery baseline of a loaded buffer names the bytes of the file, which can lack
that last ending.

Unloading a buffer removes it from the buffer list, as Neovim's `:bd` does. The
focused window moves to the previously used buffer, as `:bd` shows the alternate
buffer. The session keeps one use order of its loaded buffers. The replacement
is the most recently used other buffer, or the lowest-identity other buffer when
the order holds none. Every other window that shows the buffer closes. Windows
that show other buffers, and sidebars, stay. kvim stages the replacement buffer
before the removal. It creates one empty buffer when the list holds no other
buffer (D-001). The buffer close uses the same replacement. kvim refuses to
unload a buffer that holds unsaved changes.

Closing a buffer performs the same removal, but every window that shows the
buffer moves to the replacement and none closes. The two also differ in what the
last loaded buffer does. The unload opens the scratch buffer and keeps the editor
open. The close ends the editor instead, exactly as `:q` does, so kvim never
holds a buffer list that a window cannot show. That last close runs through the
window close, so one path protects the unsaved text (D-003).
Every other close refuses a buffer that holds unsaved changes, as the unload
does. No key binds the plain buffer close.

`Space q`, `Ctrl-Q`, and `:q` close the focused window and not the buffer. The
buffer stays loaded, and every other window keeps showing it. Only the close of
the last window ends the editor. [`input-actions.md`](input-actions.md) owns the
keys. [`windows.md`](windows.md) owns the window that takes the focus after a
close. The keys then act on the buffer that this window shows. A close keeps
Insert mode, and it ends a selection.

The buffer list has no bound of its own. A running editor always keeps one
loaded buffer, so a window always shows text.

## Saving

kvim saves through a staged atomic replacement where the platform supports it.
The save procedure is:

1. Check the kind of the file, the write permission, and an external change.
2. Write the complete buffer content to a private temporary file in the target
   directory.
3. Give the temporary file its target mode and flush it.
4. Rename the temporary file over the target path.
5. Synchronize the directory of the target, where the platform supports it.
6. Record the new file metadata with the buffer.
7. Clear the dirty state if the live buffer still has the saved revision.

A save deletes the recovery record of the session only after step 5. A power
loss therefore cannot remove both the new text and its record.

Some network and user-space file systems offer no directory synchronization and
refuse it with `EINVAL`, `ENOTSUP`, `EOPNOTSUPP`, or `ENOSYS`. Then kvim treats
the step as done. No retry can make the entry more durable there. Every other
error of step 5 makes the save indeterminate. The recovery directory follows the
same rule, and one function owns it for both.

The rename replaces the file in one step, so a reader never observes a partial
file. Then kvim preserves the existing file permissions. It resolves a symlink
to its target before it replaces the file, so the link stays. A symbolic link
never causes a write in place. Only the cases of [Write In
Place](#write-in-place) do. They are a hard link, an owner or a group that a new
file cannot take, and a directory that takes no new file.

### Permissions

The temporary file has mode 0600 while it receives the content. It then takes
the mode of the replaced file, before the rename. A new file takes the mode
that the umask gives. The staged file also takes the owner and the group of the
replaced file, so no other user can read it after the save.

A file without write permission is read-only, as in Neovim. A file has no write
permission when its mode holds no write bit, or when the system refuses a write
to the user. A privileged user therefore also meets the refusal for a mode
without a write bit. A directory that refuses writes does not make a file
read-only. It takes no temporary file, so kvim writes such a file in place.

Each save states which refusals it passes over:

| Intent | File changed on disk | Read-only file |
|---|---|---|
| Plain save | refused | refused |
| Forced save, `:w!` | written | written, and the mode stays |

An approved overwrite (D-009) is a plain save that expects the content that the
question was about. It therefore passes over that one change and no later one,
and it keeps the read-only refusal.

A forced save of a read-only file of another user in a writable directory
replaces the file. The new file belongs to the writer, as in Neovim.

Some file systems hold no file modes. They give each entry the mode of the
mount. The Linux FAT and exFAT drivers accept a mode change there and ignore it.
They refuse it to a user that does not own the entry. A network or user space
file system can also refuse it. A refused change of the mode of an entry that
kvim just created therefore stops nothing in two cases. The entry has that mode
already, or its mode shows that the file system ignored the mode of the create.
Every other refusal stops the operation, because the entry would be more open or
less open than asked.

### Write In Place

A rename would separate the other names of a hard-linked file. It would also
change the owner or the group of a file when the system refuses to give them to
the temporary file. A directory without write permission takes no temporary file
at all. kvim writes such a file in place, as Neovim does:

1. Copy the old content to a backup file, with mode 0600.
2. Flush the backup file and its directory.
3. Truncate the target, write the new content, and flush it.
4. Remove the backup file.

The backup file lies beside the target, with the name `<name>~`. When a file
already holds that name, or the name is too long, the backup takes a name of the
form `.kvim-<process>-<counter>.bak`.

A directory that takes no backup file sends it to `<state>/kvim/backup/`, as the
`backupdir` list of Neovim does. kvim creates that directory with mode 0700. The
name is the hash of the absolute target path, as for an [undo file](#location),
followed by `~`. When a file already holds that name, the name takes a number
before the `~`, from 2 up. A backup copy never replaces an existing file. A
forced save of a read-only file adds the write bit of the owner for the write,
and then it restores the mode.

A write in place is not atomic. When it fails after step 2, or the process
stops, the backup file stays and holds the old content. The message of a failed
write names it. When no backup copy can be made, a plain save changes nothing,
and a forced save writes without one.

A save failure at any step leaves the buffer dirty and usable. The user keeps
every unsaved change and can retry the save. A failed save never discards buffer
content and never leaves the temporary file in place.

Each save binds its result to the complete buffer revision that produced the
written content. If the live generation or edit version changes while the save
runs, kvim keeps the live buffer dirty. It still records the written target and
file identity. A stale `:wq` result keeps the window open.

Input waits while `:wq` or another closing save runs, as it waits while a file
that the user opened loads (D-017). A plain `:w` makes no input wait. A close, a
quit, or a reload after it waits for it, and input waits behind that operation.
[`input-actions.md`](input-actions.md#held-input) owns the rule.

`:wq` closes the window that asked for it, under the `:q` rule, also when the
focus moved while the save ran. Another focused window keeps the focus. A window
that is gone or that shows another buffer stays as it is. A failed save closes
nothing.

A format-on-save applies to the buffer that the user asked to save, also when
that buffer is hidden. One refused, failed, or abandoned operation of a write of
every modified buffer ends that run.

An embedded driver reserves an event slot before it accepts a save. A
successful save publishes `FileWritten` through that reservation. The queue has
no fixed size, so the reservation never fails. See
[`embedding.md`](embedding.md).

The temporary file stays in the directory of the target, so the rename never
crosses a filesystem boundary. Its name is `.kvim-<process>-<counter>.tmp`, so
two saves never use one temporary file. The name holds no part of the target
name, so a target name near the limit of the filesystem saves too. A stopped
process can leave such a file. It starts with a full stop, so the file tree
hides it, and a later save passes over its name.

The `atomic save` setting selects this procedure. A disabled setting writes the
target file directly, without a backup copy. See [`settings.md`](settings.md).

A save of every modified buffer writes one buffer at a time, because the editor
runs one file operation at a time. The command collects the modified file-backed
buffers into one bounded queue, starts the first write, and starts the next one
from the completed write. It reports one result for the complete run. A failed
write stops the run and reports the failure, and the buffers that the run did
not reach keep their changes. A session with no modified buffer reports that and
starts no file operation. The run runs no formatter, because a format question
names the active buffer alone and one question runs at a time. See
[`input-actions.md`](input-actions.md).

`:q` closes the focused window. While another window stays open, it shows no
message, and every buffer keeps its changes. On the last window, `:q` refuses
while any open buffer holds unsaved changes, visible or hidden (D-003). `:qa`
refuses for the same buffers. A refused quit shows the first unsaved buffer and
names it. The order is the buffer of the focused window. Then come the buffers
of the other windows from the first leaf. The hidden buffers follow, from the
oldest. If a window shows the named buffer, that window takes the focus. If no
window shows it, the focused window shows it.

The messages are:

| Case | Text |
|---|---|
| `:q` | `a.txt holds unsaved changes; save it with :w or discard it with :q!` |
| `:qa` | `a.txt holds unsaved changes; save it with :w or discard every change with :qa!` |
| `:q`, buffer without a file name | `[Scratch] holds unsaved changes; save it with :w <path> or discard it with :q!` |
| `:qa`, buffer without a file name | `[Scratch] holds unsaved changes; save it with :w <path> or discard every change with :qa!` |

`:q!` discards the changes of the focused buffer when no other window shows it
(D-008). The buffer then holds the content of its file and is clean, and the
recovery record of the session goes away. A record that still waits for a
decision stays (D-018). Then kvim reads the file through the reload path on the
worker, after a running file operation ends. A buffer without a file name, and a
buffer whose file is gone, become empty. A read that fails for another reason
keeps the text, the buffer stays modified, and the message line names the
failure. On the last window, `:q!` then refuses for the next unsaved buffer, or
ends the editor. `:qa!` discards every change and quits.

`:wq` saves first and then acts as `:q` after a current save succeeds. A failed
or stale save closes nothing.

### Save To A Path

`:w <path>` follows Neovim. The path has the rules of `:e <path>`: it is the
complete text after the command name, it expands as
[`input-actions.md`](input-actions.md#typed-paths) states. A worker resolves it.
It can lie [outside the root](#files-outside-the-root).

- A buffer without a file takes that name when the write commits. Its language
  and its colors then follow the name, and its recovery record follows the file.
- A named buffer writes a copy. The buffer keeps its own name and its modified
  state, and the copy writes no undo file.
- A path that leads to the file of the buffer is a plain save.
- A file that exists is refused, and `:w! <path>` replaces it. A link to a file
  is written through, so the link stays.
- A file that another buffer holds is refused, also for `:w! <path>`.
- A directory and a missing directory are refused.
- An editor that keeps the border also refuses a path outside the root.

A save to a path that leads to the file of the buffer formats as `:w` does. A
save that names a buffer without a file formats with the external formatter of
the new name. No formatting server holds a document of such a buffer. A copy is
not formatted, and it changes no text of the buffer.

`:wq <path>` writes and then acts as `:q`. `:x` writes only a modified buffer and
then acts as `:q`.

`:wa`, `:wa!`, `:wqa`, and `:xa` write every modified buffer in turn, as Neovim
does. A changed file asks the question of its own save. A failed save, or a save
that cannot start, does not end the run. The last report names the count of
written buffers and the first failure. It also names the count of further
buffers that were not saved and the count of modified buffers without a file
name. An example is `2 buffers written; cannot save ro.txt: the file is
read-only; use :w! to write it`. `:wqa` and `:xa` then act as `:qa`, so a buffer
that stays modified keeps the editor open.

### Unconfirmed Saves

A save or a tree change can wait without an end, for example on a network drive
that does not answer. `Ctrl-C` then ends the editor when only that wait holds the
quit (D-024). The write can still commit later, or never. The editor also ends
for a termination signal or a closed terminal. Each time, it reports each
requested save and tree change that is not confirmed.
[`responsiveness.md`](responsiveness.md#the-report-of-unconfirmed-writes) owns
the lines of the report and the exit status.

## External Change Detection

kvim records the file identity when it loads a file and after every successful
save. The file identity holds three values:

- the file size, in bytes,
- the modification time that the platform reports,
- the device and the file number that name the file on its host.

Another file that takes the path has another file number. It therefore counts
as changed, also with an equal size and an equal time. A copy that keeps the
time, a move, and two unpacked files give such a pair. A save in place keeps the
number, and the size and the time then show the change.

One comparison of the recorded identity with the current identity answers both
directions. The save reads it before it overwrites a file. The reload reads it
before it replaces a buffer. The comparison has three typed results:

| Result | Recorded state | Current state |
|---|---|---|
| unchanged | a file, or no file | the same file, or still no file |
| changed | a file | another file, or the same file with another identity |
| changed | no file | a file |
| missing | a file | no file |

kvim reads no file content for this comparison, so the check stays cheap for a
large file.

A buffer of a new file that is not saved yet recorded no file. While its path
holds no file, a check finds it unchanged and reports nothing. Only a read that
the user asks for, such as `:e!`, reports that no file is there.

A save of a changed file is a typed conflict, not an error message string. `:w`
asks before it overwrites the version on disk, and only `y` overwrites it. `:w!`
overwrites it without a question (D-009). Without an approval, the buffer stays
dirty and usable.

The question is `<name> changed on disk. Overwrite it? (y/n)`. Every save that
is not forced asks it: a command, a key, or a save before a close. So does each
file of a write of every modified buffer, and so does a save after a format.

- `y` writes, when the file still holds the content that the question was about.
  A later change asks again.
- `n`, `Esc`, and `Ctrl-C` keep the file. A closing save such as `:wq` then acts
  as `:q`, and a write of every modified buffer continues with the next buffer.
- `Enter` and the focus keys answer nothing.
- A key before the first frame of the question answers nothing, and held input
  never answers. Held input runs after the answer.
- A cancel of the host drops the question and keeps the file and the window.
- While another question is open, kvim refuses the save instead of asking.

A save writes a missing file again, because that file holds no content to lose.

## Reload

[`changes.md`](changes.md) owns the rule for an outside change (D-020, D-045).
An outside change applies to a clean buffer as one undo step. A buffer with unsaved
lines and a base text merges the change on a worker, and the outside part applies
as one undo step. A conflict keeps the lines of the user, and `:w` asks only while
a conflict stays open (D-009). A restored buffer holds no base text, so it keeps the
rule of this section until its next save or reload.

kvim keeps every open buffer current with its file. The workspace watch above
publishes one coalesced burst for each window of change. Every burst starts one
bounded check of every loaded buffer against its file. A content change names no
path, and a removed entry names only its directory. The check is one file
operation on the bounded worker service, like an open and a save, so the
terminal event loop reads no file.

The same check covers a file outside the root. No watcher observes its directory,
so such a file is checked only when a burst of the workspace arrives. Its save
and `:e` also read it. A change outside kvim therefore never gets overwritten
without a question, but the buffer can show old text until one of these events.

The check reads a file only when it must:

- a buffer without unsaved changes whose file changed follows it,
- a buffer with unsaved changes and a base text merges the file,
- a buffer with unsaved changes and no base text is compared and never read,
- a file that still holds the recorded identity is not read at all.

A buffer that no window shows reloads with every other buffer, so a background
buffer is current when the user reaches it.

**A background check never reloads a buffer that holds an unsaved change.** A
merge keeps every unsaved line. A buffer without a base text is marked instead, and the editor reports the external change once. The
mark is one of two states, and the winbar shows `[!]` for both:

- *changed*: the file changed, and the buffer keeps its unsaved changes,
- *missing*: the file is gone from its path.

A deleted file and a renamed file reach the same missing state, because the path
of the buffer names no file in either case. The buffer keeps its text and stays
fully editable, because that text is then the only copy that kvim can write. A
save writes the file again. A save and a successful reload both clear the mark.

An indeterminate save publishes its reserved
`SaveReconciliationRequired` event. It keeps the buffer dirty and queues the
existing bounded reload comparison.

An indeterminate mutation publishes its reserved
`WorkspaceReconciliationRequired` event. It does not apply staged buffer path
updates. It refreshes the tree through existing bounded reads and queues loaded
buffer reconciliation.

`FileWritten` and `WorkspaceChanged` remain definite commit facts. Visible
state claims agreement only after the reconciliation reads complete.

A clean buffer follows its file without a replacement. The worker reads the file,
compares the identity before, during, and after the read, and computes the line
difference against a snapshot of the buffer. A file whose identity changed during
the read gives no result, and its next burst checks it again. The editor applies
the difference as one edit transaction and one undo step. The generation and the
undo history stay, so `u` brings back the text before the outside change. The
language server receives it as an ordinary change. An obsolete result starts one
new check.

`:e`, `:e!`, and `:q!` reload. A reload takes the same path as an ordinary open: the
same UTF-8 rule and the same restore of the persistent undo file. A file that
grew past the large-file threshold reloads no buffer. kvim reports that,
marks the buffer as changed, and keeps its text.

Every window that shows a reloaded buffer keeps its own cursor and its own first
visible row. Both clamp to the new text, so a file that became shorter leaves no
cursor and no viewport beyond its end. A reload also ends a pointer drag over the
buffer, so a later drag event selects nothing until the next press.

A reload replaces the whole buffer. The reloaded buffer retains its stable
`BufferId`, increases its monotonic generation, restarts its undo history, and
starts its version sequence again. The persistent undo file is not part of the
reload. Its writer runs at save time. Its content check rejects a record that no
longer describes the file. Every text-derived result carries the buffer
identity, generation, and version. The editor rejects a result from an older
generation even when its version matches.

A reload publishes only while the buffer still holds the complete revision that
the check compared. The path and file target must also match. A result from a
previous generation cannot replace newer text even when both edit versions are
zero.

The language server receives the reloaded text as one document synchronization
that carries the complete reloaded buffer revision. Then kvim drops every queued
change of that buffer. No obsolete generation or version reaches the server. See
[`language-services.md`](language-services.md).

A background check reports nothing when it finds nothing that the editor cannot
follow. A refused or failed background check reports nothing at all, because the
user never asked for it. The next burst checks again.

`:e` without a path is the manual form of the same operation for the buffer of
the focused window. It reads the file whatever its identity holds. `:e` asks
before it replaces a buffer that holds an unsaved change, because the file then
replaces the only copy of that work. The answer `y` reads the file and discards
the change, and every other answer keeps the buffer. The question names the
buffer. The answer reads the file of that named buffer, never of the focused
window. An open that completes while the question waits makes another buffer
active. `:e!` discards the change without a question. `:e <path>` keeps its own
meaning and opens another file.

## Persistent Undo Files

[`large-files.md`](large-files.md#state-files) owns the rule: the undo file stores changes only (D-046).

kvim writes a persistent undo file for each saved buffer, so undo history
survives a restart.

### Location

Undo files live in one directory under the state directory:

```
<state directory>/kvim/undo/
```

The caller of the editor supplies the state directory. The same value also
holds the recovery records. No library crate reads `HOME` or `XDG_STATE_HOME`.
The `kvim` binary reads them once. It uses an absolute `XDG_STATE_HOME`, and
else `$HOME/.local/state` with a non-empty `HOME`. It ignores a relative
`XDG_STATE_HOME`, as the XDG base directory specification requires, and writes
a warning to the editor log. A `WorktreeEditor` host sets
the value with `WorktreeEditorBuilder::state_directory`
([`embedding.md`](embedding.md)).

An undo file holds the text of the edited file. Therefore kvim writes each undo
file with mode 0600, through a temporary file and a rename. It creates each
missing state directory with mode 0700. The recovery records and their lock
files follow the same rule.

`<state directory>/kvim` itself is closed to other users. When kvim uses it, and
it belongs to the user and grants any access to the group or to others, kvim
gives it mode 0700. The modes of the files below it stay, because the closed
directory protects them. Still, kvim never changes the state directory itself or
another directory that exists. A refused change is no error.

The name of one undo file is the 64-bit FNV-1a hash of the absolute target
path, in lowercase hexadecimal digits, with the `.kvu` extension. A hash keeps
every name inside the name limit of the filesystem, which a long encoded path
would pass. A hash collision cannot corrupt a buffer, because the invalidation
rule below rejects a record of another content.

Without a state directory, kvim writes and reads no undo file. All other editor
behavior is the same.

### Format

The undo file is a binary file with a fixed header:

| Bytes | Field |
|---|---|
| 0-7 | the magic value `KVIMUNDO` |
| 8-11 | the format version, an unsigned 32-bit value |
| 12-19 | the length of the saved content, in bytes |
| 20-27 | the FNV-1a 64-bit hash of the saved content |
| 28-35 | the number of steps |

The steps follow, oldest first. The last step leads to the saved content. The
file holds no base text. Each step holds:

| Field | Size |
|---|---|
| the cursor position before the step, in characters | 8 bytes |
| the line flags: 1 for a line before the step, 2 for a line after it | 1 byte |
| the number of changes | 8 bytes |
| each change: its start in characters, the removed text, and the inserted text | 24 bytes and both texts |
| the FNV-1a 64-bit hash of the step bytes above | 8 bytes |

Each text is its length in bytes and its UTF-8 bytes.

The changes of one step ascend and never overlap, as the changes of one edit
transaction do. Loading walks the chain backward from the saved content and then
replays it. The restored history uses the same transactions as a live session.

The current format version is 2. Every value is little-endian.

The record holds no redo history above the saved state. At save time kvim writes
the file, and the saved state is the newest state.

### Invalidation

kvim ignores an undo file when any of these is true:

- the magic value is not `KVIMUNDO`,
- the format version is not the current version,
- the recorded content length differs from the loaded file,
- the recorded content hash differs from the loaded file,
- the body is truncated, malformed, or above the bounds below,
- the hash of a step differs from its bytes,
- the backward walk misses the inserted text of a step,
- the replay does not reproduce the loaded file content exactly.

The last rule is the final check. It protects the buffer against a damaged
record that passed the header check.

### Bounds

| Bound | Value | Anchor |
|---|---|---|
| Steps in one undo file | 1,000 | `UNDO_HISTORY_ENTRIES_MAX`, the Neovim `undolevels` value. |
| Encoded steps of one undo file | `T`, 20 MiB | The rule of one text in memory (D-046). |
| Undo file size | the header and `T` | Structure. |

kvim writes the newest steps whose encoded bytes sum to `T` at most. The walk
stops at the first step above that sum. The older steps stay in memory for the
running session. See
[`text-model.md`](text-model.md) for the memory bounds of the history.

An unreadable, unsupported, or invalidated undo file is not an error. kvim
starts the buffer with empty undo history and continues. A failed undo file
write is not an error either, because the saved file is already correct.

The `undo file` setting enables this behavior. See
[`settings.md`](settings.md).

## Unsaved-Edit Recovery

Recovery preserves the newest unsaved text of a dirty file-backed buffer after
kvim, the terminal, or the operating system stops unexpectedly. It is separate
from atomic-save temporary files and persistent undo files. Recovery does not
restore unnamed scratch buffers because they have no stable persistent identity.

### Location, Record, And Durability

Recovery records live in:

```
<state directory>/kvim/recovery/
```

The state directory is the one that [Persistent Undo Files](#location)
describes. Without it, kvim writes and reads no recovery record.

One file has at most 588 records (D-018). The first record name is a stable hash
of the absolute target path, `<hash>.kvr`. The names `<hash>.1.kvr` to
`<hash>.587.kvr` follow. The record stores the complete target path, so a hash
collision cannot select a record for another target. A damaged record counts as
a free name.

A version 3 record stores the `KVIMRECV` magic, complete target path, disk
baseline, and buffer revision. The complete UTF-8 start text follows, with its
length and hash. Then comes an appended log of changes (D-046). Each entry
holds its length and the buffer revision after the change. It also holds the
byte offset of the change, the replaced text, the inserted text, and its hash.
The baseline is either `Missing` or the saved file length and content hash. The
reader rejects a record with an unsupported version, malformed header, target
mismatch, or invalid baseline. It also rejects a start text that is not UTF-8 or
fails its length or hash. The replay of the log stops at the first damaged entry.
An entry is damaged when it is torn, fails its hash, or is not UTF-8, or when
its replaced text is not at its offset. The changes in front of it stay. A record has no size bound: its log holds the
changes since the last save, and a save removes it.

The reader also lists a version 2 record, which holds one complete text and no
log. No version 2 record is written, and only a decision of the user removes one.

A complete new record comes with the first checkpoint of a session and with
each checkpoint after the baseline changed. The writer writes it to a temporary
file in the recovery directory. It synchronizes that file and atomically renames it over the current
record. It also synchronizes the containing directory where the platform
supports directory synchronization. Each later checkpoint appends one entry for
the change since the last one and synchronizes the record. The worker finds the
change from the common start and end of the two texts. So one edit of a whole
file appends that edit, not the text. An append first cuts a torn entry of a
failed append away. A failure leaves the old current record usable when the
durable outcome proves that the write did not commit. An interrupted or invalid
record never replaces live buffer text.

A large file gets the same log with an empty start text (D-046). Its baseline
is `Large`: the file size, the device and file number, and the checksum of the
first page. The open reads no other page, so the status of the question compares
these values. An entry of a large file names its start as a character position.
The first checkpoint writes the change from the text of the open. The worker
finds each change from the shared pieces of the two states and reads no other
page.

Restore of a large file waits for the complete load, and input waits while the
worker replays the log. The changes apply as one undo step. A change whose
replaced text still matches applies. Each other change replaces the lines around
its position with the user's text. Those lines become a conflict range in the
`Conflict` role, as a merge of follow mode marks them. A large file whose file
is gone, or whose load ended early, refuses Restore with `BaselineChanged`. The
record then stays. While a restore waits, the buffer writes no checkpoint, so the
adopted record keeps its changes. Every whole file restores for each status.

### Lock Files

A session that opens a file for editing takes one record name. It holds an
exclusive operating-system lock on a lock file beside it, `<hash>.lock` or
`<hash>.N.lock`, while the buffer is loaded (D-019). A locked name belongs to a
running editor. The system releases the lock at the end of the process, so the
mark cannot become stale. The module documentation of the record slots in
`kvim-workspace` owns the protocol:

- A claim never waits for a lock and never repeats. A held lock makes the name
  busy.
- After it gets a lock, a session checks that the lock file at the path is still
  the locked file. Otherwise the name is busy.
- Only the holder of a lock removes its lock file, before it releases the lock.
  The recovery directory therefore keeps no unused lock file, except one that a
  stopped process left. The next claim of that name takes it over.
- One process-wide set of held paths separates two editors in one process.
- A child process does not keep the lock, because the file closes on exec and
  the holder unlocks it explicitly.

On a file system without locks, each record counts as a crash record. A session
there replaces only the record bytes that it wrote itself or adopted for a
restore. It deletes only bytes that it wrote, so it never removes another record
without a decision. A view-only editor, a disabled
recovery, and a missing state directory take no lock and write nothing.

When all names are in use, edits go on without protection, and each open reports
it once. When a living process holds the file, each open reports that once, and
the session takes its own name.

All file work, also taking and releasing a lock, runs on workers. Dropping the
result of a cancelled or obsolete open is the one exception. It releases the
lock that the worker took.

### Checkpoint Scheduling And Bounds

Each accepted revision-changing edit of a file-backed dirty buffer queues a
checkpoint immediately. A buffer that becomes clean, also through undo, queues
the deletion of the record of the session. A redo writes the record again. The
terminal event loop only records the request. A dedicated committing worker
lane does the file work. Scheduling has no timer owner.

Each buffer keeps at most one active job and one newest pending job. A newer
accepted revision replaces the pending text. The event loop hands the job a
snapshot of the text, which shares the text of the buffer. Different buffers use independent
bounded slots. Every completion carries the editor instance and the buffer
identity, and the owner rejects a wrong or obsolete completion before it changes
state. Saturation, timeout, or failure retains the newest recoverable state and
reports one failure without delaying ordinary open or save work.

The realized `recovery_enabled` setting controls scheduling. No setting bounds
the recovered text.

### Open And Lifecycle

An off-loop file open lists every valid record of the file that no running
editor holds. The newest comes first. The record format holds no time, so the
order follows the modification time of the record file. Each write renames a
new file into place, so that time is the time of the text. A move keeps it.

kvim opens disk text first and never replaces it automatically (D-005). Each
listed record states whether the file still holds its baseline, holds another
text, or is gone. A session writes and deletes only its own record. A save,
`:q!`, `:e!`, a close, and a checkpoint never touch an undecided record. A
rename in kvim moves the record of the session and the undecided records of the
file to the new path. It writes each new record durably before it deletes the
old one. A rename of a directory moves the records of the loaded buffers only.

Restore applies recovered text as one undoable replacement transaction and keeps
the buffer modified, also for a changed or a gone file. The restored record
becomes the record of the session. Discard keeps the buffer text and deletes the
record. Defer keeps both, and the record stays listed. Restore and Discard take
the lock of the record first. They refuse when a living process holds it or the
record is gone.

A successful current save, a confirmed reload discard, a discard of changes, and
a clean buffer delete the record of the session. A quit that `Ctrl-C` forces
during a save keeps the record. Failed or obsolete saves,
cancelled prompts, and failed cleanup preserve it. A cleanup failure warns but
never changes a successful save into a failed save. Shutdown rejects new
checkpoint work and drains accepted committing checkpoint writes and their
ordered cleanup successors through the existing bounded shutdown path.

### Recovery Question

The editor asks about one record at a time, and only for the buffer of the
focused window (D-005). Another buffer asks when it gets the focus. The question
opens after the file is on screen. It waits while another dialog, a prompt, a
picker, or the file tree holds the keys. It also waits outside
Normal mode, inside a key sequence, and while held input waits (D-017).

The dialog holds the choices Restore (`r`), Discard (`d`), and Later (`l`).
Later is the default, and `Esc` and `Ctrl-C` answer it. With several records, the
dialog asks about the newest one first. Discard then asks about the next one.
Restore and Later stop. A buffer asks once for each open.

With several records, the dialog shows the position and the total. The count
belongs to one round of questions. An open or `:recover` starts it at 1. The
total is the number of records at that moment. When the file work of a Restore
or a Discard fails, or kvim does not accept the decision, a warning names
`:logs`. The record stays. [`neovim-parity.md`](neovim-parity.md#message-texts)
owns each text.

`:rec[over]` reads the records of the active file again on a worker and asks. It
works on a modified buffer. It keeps the record name and the lock of the session.

[`embedding.md`](embedding.md) owns the `WorktreeEditor` recovery identity,
typed events, candidate list, and addressed decisions. `MemoryEditor` remains
filesystem-free and has no recovery behavior. See
[`responsiveness.md`](responsiveness.md).

### Questions In A Small Window

One rule holds for each question of kvim: a confirmation and the recovery
question. Then kvim draws the first form that shows the complete text and its
answers.

1. The dialog, when the body of the window holds it.
2. Rows at the bottom of the editor, as many as the text needs. Rows break between
   words. A text that needs more rows that way fills each row completely.
3. Otherwise the bottom rows show `window too small`. The question stays open,
   and nothing changes until the window is larger.

The rows end with the answer keys, such as `(y/n)`. They show no focus, so only a
named key chooses, and `Enter`, `Esc`, and `Ctrl-C` answer the safe choice. The
question about a changed file keeps its stricter keys.

A key answers only a question that the last frame showed. In the third form, no
key and no pointer event answers. A resize needs a new frame first. The `kvim`
binary passes each key that already waits in the terminal to the editor before
the first frame of a question. A key that the user typed before the question
decides nothing. The open question ignores that key. The question draws above
each other layer, also above the picker.

The number of rows follows from the text and the window size, so it is no limit.

## File Tree

The file tree is a fixed-width sidebar on the right side of the terminal. See
[`windows.md`](windows.md) for the sidebar rule.

The tree expands directories lazily. It reads a directory only when the user
expands it, when a reveal needs it, or when a refresh needs it. Directory reads
run off the event loop through the same request pattern as the file operations
above. The tree model itself performs no filesystem work. It reports the next
directory that needs a read, and the event loop applies the completed listing as
one transition.

The tree orders entries deterministically. A directory sorts before a file, and
two entries of one kind sort by name. A symbolic link takes the kind of its
target, so an expanded link to a directory shows that directory.

The first loaded spelling of one resolved directory owns that subtree. A later
contained symbolic-link alias stays visible as a directory, but its read shows
an incomplete notice and repeats no child. This rule also applies to a link that
resolves to the worktree root.

### Row Layout

Every row of the sidebar holds the same five parts, from the left edge:

1. One mark cell. The selected row paints its mark there, and every other row
   keeps the cell blank, so one mark never moves a name.
2. The indent guides. One level costs two cells. The first level draws no guide,
   because the header row above it is no sibling of the first entries.
3. Two glyph cells. They hold the icon of the entry, or the expansion marker of
   a directory while the tree hides its icons.
4. The name of the entry, and the suffix of the row state behind it.
5.  One Git mark cell at the right edge. Every row reserves it. A row without a
   recorded Git state keeps it blank. So one mark never moves a name and never
   covers one. When text reaches this cell, the final three visible text cells
   fade toward the row background. Short text keeps its normal color.
   [`git.md`](git.md) owns the marks and their states.

An indent guide is one box-drawing character of one terminal cell. A level that
holds a further entry below the row draws a trunk, and the last child of a level
closes it with an elbow. The theme colors the guides through their own role, so
they never read as one name.

The header row names the workspace root. It shortens the home directory of the
user to `~`, as the reference shell does. It carries an open-directory glyph in
the same cells that an entry row uses. The sidebar reads the home directory
once, when it opens, so the render path performs no ambient read.

The selected row paints one band over the complete width of the sidebar, so the
reader finds it at any indent depth. It also marks the left edge of that band.
The sidebar leaves every row below the last entry empty. It shows no
end-of-buffer marker, because that marker belongs to a buffer window.
[`windows.md`](windows.md) owns the marker rule.

### Row States

One row takes exactly one state, which decides its color and its suffix:

| State | Appearance |
| --- | --- |
| Directory | The name takes the title color. |
| File | The name takes the normal text color. |
| Generated | The name dims, because the entry holds machine output or the Git ignore rules name it. |
| Held | The name dims and gains the suffix of the pending file operation. |
| Omitted | The row dims and turns italic. It counts entries, it names none. |
| Incomplete | The row warns and turns italic, because a read kept entries out. |

The generated names are a small fixed list beside the icon table: `.direnv`,
`.git`, `__pycache__`, `node_modules`, and `target`. The list is presentation
data, like the icon table, and it selects no parser and no language server. The
workspace watch below ignores exactly these names, so one list answers both
questions.

An entry that the Git ignore rules name takes the same state, so the two rules
extend each other and never disagree about one row. The fixed list stays the
answer for a workspace that is no repository and for a host without `git`. The
Git mark separates the two cases. [`git.md`](git.md) owns that decision.

The name of a changed file takes the color of its Git state. A directory keeps
the title color, because its state rolls up from the entries below it and names
no change of the directory itself.

A held entry carries the mode of the file-operation clipboard, never two
separate flags. So the row can never report a cut and a copy at one time. The
suffix is ` (cut)` for a move and ` (copied)` for a copy. The tree reads the one
file-operation clipboard for this state and keeps no second copy of it.

An omitted row and an incomplete row must not read alike. A count of hidden
entries reports a choice of the reader, so it stays quiet. A truncated or a
failed read keeps entries out that the reader expects, so it warns.

The tree search marks every matched name over the state of its row. So a match
inside a dimmed or held entry still reads as one match. The public sidebar row
reports this bounded span as a zero-based start and length in Unicode
scalar-value characters of its label. These values are not byte offsets or
terminal-cell columns.

### Icons

The tree paints one icon before each name. The icon set follows the
`nvim-web-devicons` set of the reference configuration.

The icon table lives in the interface layer as presentation data. It keys on the
file extension and on a well-known file name, such as `Cargo.lock` or
`.gitignore`. A well-known name wins over the extension, and every other file
receives one default icon. A directory carries an open icon or a closed icon,
which follows its expansion state. [`architecture.md`](architecture.md) records
this one narrow exception to the language-adapter rule. An icon never selects a
parser, an indent rule, a comment token, or a language server.

The table covers Rust, Lua, TOML, YAML, JSON, Nix, lock files, Markdown, shell
scripts, Git files, images, and the license file of a repository. Every glyph
occupies one terminal cell.

The theme colors each icon through an icon role, such as code, configuration,
document, script, version control, generated, media, or unknown. A call site
names the role, never a color. The public sidebar row also reports the exact
one-cell glyph from this table, so a host can reproduce Kvim's painter without
copying the table. See [`windows.md`](windows.md).

The same table also holds one icon for each which-key command group: search,
code, window, buffer, and file tree. It holds one default icon for every other
command. `input` names the group of a command, and this table names the glyph
and the role, so no interface value reaches the input layer. See
[`input-actions.md`](input-actions.md).

An icon needs a patched font. The `file tree icons` setting turns the icons off
for a terminal without one. See [`settings.md`](settings.md). One setting turns
every glyph of the tree and of the which-key overlay off together. The glyph
cells of the tree keep their width in both states, so the names stay aligned.
Without the icons a directory shows the expansion marker in those cells, so the
state of a directory stays visible without a patched font. Every which-key
column loses the same cells instead, so the columns of the overlay stay
aligned.

### Visibility

The tree hides an entry whose name starts with a full stop, and the names
`.DS_Store` and `thumbs.db`. One command shows every entry again.

Every directory counts the entries that this policy keeps out of its own rows.
It closes its entries with one row that names the count, for example `(5 hidden
items)`. The count reports the existing decision. It never changes which entries
the policy hides, and a directory that hides none carries no such row. The row
names no entry, so the selection never rests on it. The policy that shows every
entry needs no count, so the rows lose it again.

### Tree Search

The tree search behaves like the buffer search. It removes no row. It marks
every name that holds the query, compared without case, and one key pair moves
the selection between the marks in row order. The move wraps at the first and
the last match, as `n` and `N` wrap in a buffer window.

A match may sit below a directory that is closed, or inside a directory that the
tree never listed. The search therefore reads the directories of every loaded
listing through the bounded worker service, never on the event loop. It opens
the directories above each match.

The tree records the owner of every open directory before it opens anything. So
the end of a search is one commit instead of a rollback. Every directory that
the search opened closes. Every directory that the user opened stays open. A
directory that the user opens while the search runs therefore survives the end
of that search. `Esc` and `Ctrl-C` both end the search, and an empty query ends
it as well.

The sidebar header shows `… ` before the root path while a directory read waits.
The wait is for an open directory without its first listing, or for a read of a
search. A refresh of a listed directory keeps its old listing and shows no mark.

kvim reads no Git ignore rules for the tree in the first release. The dimmed
generated names above are a fixed presentation list, not a Git ignore rule.

### Sidebar Focus And Operations

The sidebar owns every key while it holds the focus.
[`input-actions.md`](input-actions.md) owns the key table.

`l` expands the selected directory, and `h` collapses an expanded directory. On
a file, and on a closed directory, `h` selects the directory that holds the
entry. `l` on a file opens that file in the editor window, as `Enter` does, so
one key always moves the reader deeper into the tree. An operation that
needs text, such as a rename, an add, or a search, reads one line through the
prompt of the message line. The tree opens no second input mechanism.

The rename prompt starts with the name of the selected entry, so a reader who
changes one character never retypes the whole name. The seed keeps the whole
name, including any extension. Its cursor opens at the end of the stem,
before the extension, so a reader who edits the stem never moves the cursor
first.

`Path::file_stem` decides where the stem ends. A name with no dot, such as
`Makefile`, places the cursor at the end, because the whole name is the stem.
The leading dot of a dotfile is not an extension separator. So `.gitignore`
keeps its whole name as the stem and its cursor opens at the end too.
`.config.toml` keeps `.config` as its stem. A name with more than one dot, such
as `archive.tar.gz`, places the cursor before the LAST dot, after `archive.tar`.
This is because kvim holds no table of compound extensions such as `.tar.gz`.
Such a table would be a second vocabulary to maintain. The seed adds no
directory part, because a rename resolves the typed name against the directory
of the selected entry. The add-file and add-directory prompts start empty,
because they name a new entry, not an existing one. A rename prompt while no
entry is selected also starts empty. The submitted name then reports the same
refusal that an empty prompt reported before the seed existed.

The add-file prompt reads one path below the destination directory, not only
one name, so one key creates every form of new entry:

| Typed text | Result |
|---|---|
| `bla.txt` | One file `bla.txt` |
| `bla/` | One directory `bla` |
| `bla/bla.txt` | The directory `bla`, and the file `bla.txt` inside it |
| `a/b/c/` | The directories `a`, `a/b`, and `a/b/c` |

A separator at the end of the text makes the last name a directory. A text that
ends with no separator makes the last name the kind of the command. That kind is
a file for the add-file prompt and a directory for the add-directory prompt.
Every name before the last one names a directory.

Only `/` divides the names, because kvim runs on macOS and on Linux. A backslash
is an ordinary character of one name there, so `a\b` creates one entry whose
name holds the backslash.

Every name of the path obeys the rules that one entry name obeys. The prompt
refuses an empty text, a name above the byte bound, and a path above the
component bound. It also refuses a name of `.` or `..`, a separator at the
start, and two separators beside each other.

A directory of the path that the workspace already holds needs no create, and
the operation creates only the missing levels. A level that holds a file
refuses the whole operation and names that file, because no entry can live
inside a file.

The rename prompt still reads one entry name and refuses a path. A rename
resolves the typed name against the directory of the selected entry.

The add-file prompt covers the add-directory prompt, so the key preset binds one
add key only. The `tree-add-directory` command stays published for an embedding
host. See [`input-actions.md`](input-actions.md).

The tree runs one workspace operation at a time, as the file operations do. The
event loop takes the next directory read after every completed operation. So the
reads of one reveal or one refresh reach the worker in order. A cancelled, timed
out, or refused operation changes no workspace state and no buffer.

kvim applies one completed mutation as one transition. The transition updates
the path of every affected buffer, refreshes only the changed directories, and
reveals the new entry.

### Reveal And Refresh

Reveal expands every parent directory of one path and selects that entry. It
loads only the directories on that path.

A refresh also asks for the repository state again, as a save and a workspace
mutation do. [`git.md`](git.md) owns the refresh triggers.

Refresh reads one expanded directory again. The reconciliation keeps every
expanded directory and the selection while their entries still exist. It drops
the state of an entry that disappeared. A selection whose entry disappeared
moves to the closest visible parent.

Collapsing a directory drops its loaded entries, so the loaded state stays
inside the bound below and a later expansion reads current entries.

### Workspace Watch

A watcher observes the workspace root, so the tree follows a change that another
program made without a refresh command.

The `runtime` module owns the watcher, because it is the one portable boundary
for the `notify` dependency. See [`architecture.md`](architecture.md). The
watcher converts every platform event into one typed value, and no `notify` type
crosses that boundary. The typed kinds are `Created`, `Removed`, `Renamed`,
`Modified`, and `Unknown`, which a platform reports when it names no kind. Each
event resolves against the watcher instance's `WorktreeRoot` before publication.
An outside, escaping, or cross-root event is dropped and marks the next
published burst as incomplete. Resolution proves confinement only. The published
event keeps its lexical path. So a link event refreshes the directory that
contains the link instead of the directory that contains its target.

The watcher runs its platform callback and one coalescing task beside the event
loop. The loop reads one published burst as it reads a language event, and it
performs no filesystem work of its own.

The start of the watcher places no watch and reads no directory. The coalescing
task performs the registration on a blocking thread. So the editor draws its
first frame before the first watch exists and a large workspace delays no frame.
[`responsiveness.md`](responsiveness.md) owns the start-up ordering.

No watch covers the window between the first frame and the completed
registration. The coalescing task therefore publishes one burst of `Dropped` as
it opens its stream. The sidebar then reads every expanded directory again. The
editor checks every loaded buffer against its file. So a change inside the
window reaches the editor through those reads. The burst follows the
registration, so every change after it reaches a watch and no change falls
between the two.

One logical change writes many platform events, and one compiler run writes
thousands. The watcher therefore collects events for `WATCH_COALESCE_WINDOW` and
publishes one burst for that window. Then kvim coalesces itself instead of
adding a debouncer dependency. It does so because the burst is a small pure
accumulation over typed values. It tests without a filesystem.

[`changes.md`](changes.md) adds the changed files to the burst, because follow mode
needs each path.

The burst names the directories whose listing may have changed. `Created`,
`Removed`, `Renamed`, and `Unknown` name the directory of the path. `Modified`
names no directory, because the entries of that directory stay the same. A burst
records a content change instead. The sidebar asks again for the repository
state, as a save and a mutation already do. [`git.md`](git.md) owns the refresh
triggers.

The tree reads only the directories that the burst named. Every read takes the
ordinary refresh path, so the expansion, the selection, and the first visible row
all survive.

Every burst also starts one bounded check of the open buffers against their
files. The Reload section above owns that rule.

The watcher ignores the generated directory names of the row-state list above:
`.direnv`, `.git`, `__pycache__`, `node_modules`, and `target`. The file tree and
the watcher read one list, so a hidden row and an unwatched directory can never
name two different sets. A workspace whose own root carries such a name still
reports every change inside it, because the comparison starts below the root.

The list limits the registration first. The watcher walks the workspace once,
after the first frame, and adds one watch for each directory that stays. It
reads no directory below an ignored name. Every watch covers one directory
alone, so the platform adds no watch of its own inside an ignored subtree. One
recursive watch over the root would read that subtree instead. Linux then adds
one kernel watch for each directory below the root. So a repository with a large
build output directory costs tens of thousands of system calls. Such a
repository also reaches the watch limit of the host. The registration then
covers a part of the workspace, and the Watch Coverage section below owns that
report.

The registration adds every directory in one batch and applies the batch once.
A platform that keeps one event stream, as macOS does, rebuilds that stream for
each applied change. One measured tree of 1112 directories costs 105 ms as one
batch, and 71 s as one call for each directory.

The filter of the same list also runs inside the platform callback, before every
mark, so an ignored subtree costs no later work. One list
answers the registration and the callback, so the two rules can never disagree
about one directory.

The walk has no bound of its own (D-022). The watch limit of the host is the
bound, and the Watch Coverage section below owns its report. A directory that
the process cannot read loses its subtree, and a platform that also refuses the
watch of that directory loses its entries. Its parent still reports every change
of the directory itself, so one refused directory never stops the watch. A
symbolic link adds no watch, because the entry type names the link itself. So no
link watches one tree twice, and no link builds a cycle. The walk therefore
reads each directory once. Every path of the walk is a worktree path, so the
path bound of that type ends a chain of directories. A directory whose path that
type refuses carries no watch, and the walk reports it as a gap. The owner of
the watch stops a walk at a shutdown (D-023).


Linux reports a full event queue of the kernel as one event without a path.
That report marks the burst as dropped. The lost event can be the removal of
any directory, so the task then forgets every directory below the root and
walks the workspace again.

The platform callback holds no queue. It marks the directory of each event in
one set, with one flag for a lost event, and it wakes the coalescing task. The
set holds at most one mark for each watched directory, so a burst of any size
loses no event inside kvim.

The task reads every directory that the burst names, and it walks each
directory below them that the registration misses. It stops at a directory that
the registration already holds, because that directory reports its own new
entries through its own watch. One burst therefore costs one directory read for
each directory that it names, and one full walk of each new subtree.

The task adds the new watches in one batch, and it adds them before it publishes
the burst. The consumer then reads the named directory while the new watch
already runs, so no change escapes both the read and the watch. The task also
holds the set of watched directories. So a burst that names an unchanged
directory adds no path, opens no batch, and rebuilds no event stream.

The later registration follows the same rules as the walk at start. The
set also records a stable non-missing platform refusal, so one refused directory
costs one attempt instead of one attempt for each burst. A skipped or disappeared
directory stays outside the set. A later burst can retry it.

The coalescing task publishes into one slot. A burst that arrives while the
event loop still reads merges into the waiting burst, so no burst displaces
another. Only a lost event of the platform, a failed platform read, and an
event path that its root refuses mark a burst as `Dropped`. The sidebar then
reads every expanded directory again instead of trusting an incomplete set, so
a loss never leaves the tree stale.

A platform callback failure sets the lost flag and wakes the task. The task then
publishes a `Dropped` burst even when no later filesystem event arrives.

`notify` receives only UTF-8 absolute paths on macOS and Linux. A non-UTF-8 root
ends registration through the normal start failure. A non-UTF-8 descendant
reports incomplete coverage and receives no platform watch.

A host that refuses the watch leaves the editor fully usable. The editor names
that state once for each session and the refresh command reads the workspace by
hand. That report shares one flag with the coverage report below, so one session
shows one watch report.

The registration runs after the first frame, so a host that refuses the root
refuses it there. The coalescing task then ends and closes its published stream.
The event loop reads that end as the report that no watcher observes the
workspace. It names the state once, as a refused start already does.

### Watch Coverage

One registration can cover a part of the workspace. The platform refuses one
watch at the watch limit of the host. The walk also leaves out a directory that
no watch can name. Its path passes the path bound, its name is not UTF-8, or it
does not stay inside the worktree. Both causes leave a directory of the
workspace without a watch, and both keep every other feature of the editor.

Every burst carries that coverage. The value holds the number of refused
directories and the cause of that refusal. It also holds whether the walk left
out a directory that no watch can name. A registration that covers the whole
workspace names no gap, so a complete watch reports nothing.

The burst that opens the stream carries the coverage of the first registration.
The report therefore reaches the editor with the first published value, before
the user changes one file. Every later batch carries its own coverage with the
burst of the same window. So a directory that appears after the start reports
its own gap as well.

A directory that another program removed between the walk and the watch call is
no gap. That directory holds no entry to watch, and its parent still reports the
removal.

The report names the cause, because the two causes need two different actions.
The user raises the watch limit of the host. No setting gives a watch to a
directory that no watch can name, so the refresh command reads the workspace by
hand instead.

The `runtime` module names the setting that holds the limit, because it is the
one portable boundary of the watcher. Linux names that setting
`fs.inotify.max_user_watches`. A platform that publishes no such name reports
the refusal and its count alone.

The editor shows one watch report for each session. The missing watcher and the
partial registration share one flag, so the first report of a session wins. A
session that reported a partial registration shows no later missing-watcher note.
A session that reported the missing watcher shows no later coverage note. The
editor accepts that trade for a quiet message line, because the two reports name
the same loss and offer the same manual refresh.

### Watch Bounds

The watcher holds two fixed values. Every other bound of the watcher is the
watch limit of the host, which the Watch Coverage section reports (D-022).

| Value | Constant | Value | Anchor |
|---|---|---|---|
| Window of one burst | `WATCH_COALESCE_WINDOW` | 50 ms | The default watcher debounce of nvim-tree, the file tree of the reference configuration (D-007). The value is a delay, not a limit. |
| Waiting bursts | `WATCH_BATCH_QUEUE_MAX` | 1 | Structure: a new burst merges into the waiting burst, so one slot loses nothing. |

### Tree Bounds

| Bound | Constant | Value | Rationale |
|---|---|---|---|
| Bytes of one entry name | `TREE_NAME_BYTES_MAX` | 255 | A Linux filesystem such as ext4 stops one name at 255 raw bytes. macOS stops one name at 255 UTF-16 code units instead. One UTF-8 byte never encodes less than one UTF-16 code unit. A name within 255 UTF-8 bytes therefore stays within the macOS limit too. |

A directory above the entry bound shows its first entries in the order above and
reports the truncation as one visible row. The tree never shows a partial
directory without that report. An unreadable directory reports the same way.

The rename prompt reuses `TREE_NAME_BYTES_MAX` as the largest number of
characters that a reader may type, because it reads one entry name. The add-file
and add-directory prompts read one path, so they reuse `WORKTREE_PATH_BYTES_MAX`
of `kvim-path` instead.

One character never encodes in fewer bytes than itself. Such a cap therefore
never stops a reader short of a text that the submission then accepts. A text
built from wide characters can still pass this cap and later meet the byte bound
at submission. That refusal names the real limit, so the reader learns the true
bound instead of meeting a silent block while still typing.

The submission of one add prompt applies the two bounds that one path carries.
Every name of the path meets `TREE_NAME_BYTES_MAX`. The number of names of the
whole contained path meets `WORKTREE_PATH_BYTES_MAX` of `kvim-path`; the
component count follows from that byte bound. The destination directory holds
names of its own, so that bound covers the destination and the typed path
together. A path that meets both bounds stays under the typing cap, so the cap
blocks no acceptable path.

## Workspace Mutations

A workspace mutation creates, deletes, renames, copies, or moves files and
directories. kvim validates the complete mutation before it changes anything on
disk. Validation checks:

- that the source exists and is a supported kind,
- that every level above a new entry holds a directory, or holds no entry at
  all,
- that the destination holds no entry, or that the user approved the overwrite
  of exactly that entry,
- that the source and the destination name two entries, except for a copy into
  its source directory,
- that two sources of one mutation do not claim one destination name,
- that the destination stays inside the workspace and holds no parent-directory
  component,
- that a directory does not receive one of its own parents,
- which loaded buffers the mutation affects,
- whether an affected buffer is dirty.

One create may name directories that the workspace does not hold yet. The plan
then holds one create for each missing level, from the top down, and one create
for the entry itself. The path carries the component bound of `kvim-path`, so
that bound also bounds the number of creates of one plan. A failure of one level
removes every entry that the same call already made. So the reader learns which
level failed, and the workspace keeps the state that it held before the call.

A rename prompt, a delete question, and the file-operation clipboard name an
entry with its kind: file or directory, and link or not. A change acts on that
entry only. An entry that is gone or of another kind refuses the complete
change. The tree refuses it when it shows the difference, and the worker checks
again.

A rename or a move that changes only the spelling of a name, such as its case,
is a plain rename. This holds on a file system that ignores the case. The
identity of the entry decides this, not the text of the two names. A hard link
is listed under its own name, so it stays a taken destination.

A mutation plan contains capability-relative operations only. Kvim revalidates
every source, parent, and destination immediately before commit. It never
replaces a destination that changed without the exact prior approval.

A copy into its source directory selects a free sibling name automatically.
The first candidate adds `_2`, and later candidates increase that suffix. For a
file, the suffix precedes the final extension. An extensionless file or dotfile
adds the suffix to its complete name. A directory also adds the suffix to its
complete name. A name that already ends in a numeric suffix keeps that suffix
and adds a new one. For example, `AGENTS.md` becomes `AGENTS_2.md`, `.gitignore`
becomes `.gitignore_2`, and `draft_2.md` becomes `draft_2_2.md`.

Candidate selection lists the directory once on the worker service and takes
the first free suffix. A suffixed name that is no valid path returns a typed
refusal and changes nothing. A move onto itself still refuses the mutation. A collision in another
directory still follows the normal overwrite flow.

kvim builds one staged transition that describes the filesystem operation and
every affected buffer path. It applies the filesystem operation first. It then
applies the buffer path updates as one visible state change. A validation
failure or a filesystem failure leaves both the workspace and the buffers
unchanged.

An embedded driver reserves event capacity before it accepts a mutation. A
successful create, delete, rename, copy, or move publishes one bounded
`WorkspaceChanged` fact. Saturation refuses the mutation before it starts.

A buffer of a moved or renamed entry follows that entry and keeps its identity.
If a moved buffer takes the path of another buffer, that other buffer closes,
and each window of it shows the moved buffer. Its undo history, recovery
record, and language server document follow the moved buffer. A move onto a
path whose buffer holds unsaved changes refuses. It also refuses when the file
of that buffer is gone, because the buffer then holds the only copy. A buffer
that the user edits after `Ctrl-C` released the move stays beside the moved one.
It counts as changed on disk, whatever the size and the time of the two files,
so a checked save of it asks first (D-009).
A buffer of a removed entry stays loaded, so the user keeps the content. kvim
refuses to remove an entry whose buffer holds unsaved changes.

A buffer belongs to the entry that its path names without a link. A removal, an
overwrite, and a move through a linked directory therefore meet the buffers of
that entry. A mutation of a link itself meets no buffer of its target, because
the target stays.

A removal destroys data, so kvim asks the user before it removes an entry. The
question names the entry, or the number of entries. A cancelled question removes
nothing and changes no workspace state. The removal is staged when the answer
arrives, not when the question opens. So an entry that disappeared meanwhile
reaches no worker. [`input-actions.md`](input-actions.md) owns the keys of the
question.

### Overwrite

An overwrite destroys the entry that holds the destination, so kvim asks the
user before it replaces one. A rename or a transfer onto a free destination
asks nothing.

A taken destination refuses the mutation first, exactly as it did before this
capability. The refusal carries every taken destination and its kind back to the
editor, and the editor then asks one question. The question names the entry, or
the number of entries. The answer `y` replaces the named destinations. Every
other answer leaves every source and every destination unchanged.

The existence check runs on the bounded worker service with the rest of the
staging, so the terminal event loop reads no filesystem state. The question
therefore follows the result of the operation that the user asked for, not a
key alone. [`input-actions.md`](input-actions.md) owns that rule.

The answer carries the destinations that the question named, with the kind that
the first staging observed. Then kvim stages the operation again and replaces
exactly those destinations. The world can change while the question waits, so
the second staging decides again:

- a destination that became free needs no overwrite and takes the free path,
- a destination that changed its kind refuses the mutation, so no answer
  destroys a directory that took the place of a file,
- a destination that the question did not name refuses the mutation, as every
  taken destination does.

kvim refuses to overwrite a destination whose buffer holds unsaved changes, as
it refuses to remove such an entry. That refusal reaches the user before the
question, so the user never approves a mutation that the second staging rejects.
A buffer of an overwritten file without unsaved changes closes when a moved
buffer takes its path. Otherwise it reloads through the workspace watch above.
Held input never answers the question.

### Staged Application

A copy or a move writes every entry under a temporary name beside its
destination first. The commit then renames the temporary names, which is one
cheap step inside one directory. A failure at any step undoes every staged step,
so a paste of several paths never leaves half a result. The temporary name has
the form that the save procedure above uses.

A copy keeps the permissions of each entry. A copied file is private until it
holds its content, and a copied directory is private until it holds its
entries. A copied directory always keeps the access of its owner. A named pipe,
a socket, or a device refuses the copy.

A removal renames every entry to a temporary name beside itself, which is the
visible removal, and then removes the temporary names. A failed rename restores
every renamed entry. A failed removal after the commit leaves one hidden
temporary entry, which the default visibility rule keeps out of the tree.

An overwrite adds one step to the commit. The commit renames the entry that
holds an approved destination to a temporary name beside itself, which parks it.
It then gives that destination to the staged entry. A failure of any later step
puts every parked entry back under its own name, so a failed overwrite leaves
the destination unchanged. The commit removes the parked entries only after
every destination holds its new entry. An overwrite therefore never destroys the
destination before the replacement is complete.

A directory never receives itself or one of its descendants. The check compares
the resolved entries, so a link cannot hide that case. The recovery record of a
renamed file that no buffer holds also follows the resolved paths.

kvim moves an entry with one rename. It performs no copy across a filesystem
boundary in the first release, and it reports the refusal of the platform
instead.

### Mutation Bounds

| Bound | Constant | Value | Rationale |
|---|---|---|---|

After completion, kvim refreshes only the affected workspace state. It does not
rebuild the complete tree.

## File-Operation Clipboard

The file-operation clipboard holds copied or cut workspace entries. It is
distinct from the text registers that `editor` owns and distinct from the system
clipboard. A file operation never reads a text register. A text paste never
reads the file-operation clipboard.

A cut entry stays in place until a paste completes, because the clipboard
records the intent only and the paste builds the move. A cancelled paste leaves
the source unchanged. The tree marks the row of every held entry, so the reader
sees the pending operation.

kvim releases the held entries after one completed workspace mutation. So one
cut never moves the same entry twice, and no row reports an operation that
already finished. `Esc` and `Ctrl-C` in the sidebar cancel the pending operation
together with the tree search, which releases the held entries as well.

The clipboard holds every entry that the user marks.

## Pickers

One bounded picker framework serves file search, ripgrep search, and buffer
search. A picker owns a prompt, a bounded candidate list, a fuzzy filter, a
stable selection, keyboard navigation, and an asynchronous preview. The three
pickers differ only in the source of their candidates and in what one accepted
row opens:

| Keys | Source | An accepted row |
|---|---|---|
| `Space ff` | The workspace walk | Opens the file |
| `Space f/` | The ripgrep search | Opens the file at the matched line |
| `Space o`, `Space fb` | The loaded buffer list | Shows the buffer |

The picker covers the complete terminal and keeps no padding on either axis. An
optional title row centers the picker kind and keeps the `esc` close key at its
right edge. A narrow row yields the title to that hint rather than printing over
it. The three kinds keep the titles `Files`, `Search`, and `Buffers`.

The prompt follows the title row, and an empty query shows a muted `Search`
placeholder instead of a bare prefix. The right edge of the same row carries a
`matched / total` counter, which names the matched rows and the held candidates.
The typed query owns that row, so a row that cannot hold both drops the counter
instead of printing over the query.

An optional header row names the result list with a centered `Results`. The
result list ascends from that header, so the best match sits next to the prompt.
An optional hint row below the results names the picker keys. A terminal too
short for the title row, the header row, and the hint row drops all three
together. It keeps at least one result row.

A wide layout gives the preview 75 percent of the width, on the right, under its
own centered title. That title names the file of the selected row. No region
carries a divider glyph: one blank row and one blank column separate the
regions. See [`windows.md`](windows.md).

One result row paints its columns from the left edge. They are the selection
marker, the icon of the file, the filename, and the line of a search match. The
directory that holds the file and the matched text of a search row follow. Every
column clips at the right edge, so a narrow result column writes no cell outside
the row. Every row reserves a two-cell marker column, selected or not, so the
icons and the filenames of every row line up on one column. The selected row
fills the complete row with an accent band and writes the marker glyph in that
column.

A directory that is too long for its row loses its end. The directory of a file
[outside the root](#files-outside-the-root) loses its start instead. A `<` marks
the cut, because its end tells where the file is. A query matches the directory
as the row shows it before the cut.

The filename normally carries the title color and the directory a dim color, so
the reader finds the name first. A selected row keeps the readable foreground of
its band for both, because the accent color would vanish against the accent
background. A search row names its line the way a reader counts lines, from one.

The one file-tree icon setting turns the icon column off. A hidden icon reserves
no cell at all, so the rows stay aligned without a patched font. The row text
comes from the name and the directory of the candidate, so the picker keeps one
row vocabulary. See [Icons](#icons).

A terminal that cannot hold a readable preview column and a readable result
column shows the results alone, over the complete width.

[`input-actions.md`](input-actions.md) owns the keys of the picker.

### Ranking

`kvim-fuzzy` owns the scoring rule and the ranking rule. `score_candidate`
scores one candidate against one query. `rank` turns those scores into one
ordered list of source indexes. Neither name a path, a buffer, or a picker. So a
host that ranks a list of its own values holds the same rule without this
charter. [`architecture.md`](architecture.md) records the crate. Consumers call
`kvim-fuzzy` directly instead of through a workspace wrapper.

`Picker` keeps the file, search, and buffer vocabulary alone: the candidate
list, the accepted target, and the preview. Its query, its ranking, its match
list, and its selection live inside one `kvim_ui::Selector`. It is the
domain-neutral mechanism that also serves a host of its own vocabulary. `Picker`
and `Selector<R>` both use `kvim_fuzzy::rank`, so the rule that turns a score
into an ordered list exists in one place. Command-line completion also calls
that rule directly over borrowed workspace candidates.
[`architecture.md`](architecture.md) records the layer edges.

The fuzzy match is a subsequence match without case. Each matched character
scores by its position. A character that follows the previous match scores most.
A character at the start of one word scores next. Every other character scores
least. The characters between the first and the last match cost one point each,
so a dense match ranks above a spread match.

The match runs against the filename first, and a match there receives the weight
`FUZZY_NAME_WEIGHT`, because the row shows the filename first. Only a query that
the filename does not hold reaches the complete path.

The order of the result list is total, so two equal queries always produce one
order:

1. the higher score first,
2. then the shorter row,
3. then the earlier candidate of the source.

The source order is deterministic. The walk returns its directories in the tree
order. `rg` returns its matches in its own output order. The buffer list ascends
by buffer identity. An empty query keeps that source order.

The search picker sends its query to `rg`, so its rows already answer the query.
It applies no second filter over the filenames.

The selection follows its candidate across one refiltering while the query still
keeps that candidate. A selection that the query drops returns to the best row.
The selection also follows its candidate into a replaced candidate list. So a
list that a source sends again never moves the reader to another entry. A
candidate that the new list does not hold returns the selection to the best row.

The command-line completion of the path argument of `:e[dit]` ranks with the
same rule, so one ranking serves the picker and the command line. See
[The Walk Of The Command Line](#the-walk-of-the-command-line).

### Git Ignore Rules

The file picker walks the workspace through the same bounded directory reader as
the file tree. It drops every file that the Git ignore rules name, and it always
drops the `.git` directory.

The walk reads the `.gitignore` file of every visited directory. It supports
this pattern subset. It has a comment line, an empty line, and a negation with
`!`. It has a directory-only pattern with a trailing `/` and an anchored pattern
with a leading `/` or with an inner `/`. It has the globs `?`, `*`, and `**`.
The innermost ignore file decides first, and the last matching pattern of one
file wins.

A pattern matches by path component, as in Git. `?` and `*` stay inside one
component. A component `**` names any number of directories, and none too:
`**/build` names `build` and `src/build`, and not `src/rebuild`. A last
component `**` names everything inside the directory before it. Two stars
inside a component act as one star.

The walk reads no global ignore file, no `.git/info/exclude`, and no Git
configuration, because it starts no Git process.

The search picker also disables ripgrep configuration, link following, parent
ignore files, and global ignore files. Each result path must resolve to one
existing contained file before publication. The search runs `rg --null`, so a
NUL byte ends the path of each record, and a path that holds a colon stays one
path.

The search output streams in parts of `RIPGREP_PART_BYTES` (D-046). The picker
shows each part at once. It asks for the next part only while it holds fewer
rows than the user reached and one screen more. The full pipe then stops `rg`,
so the search needs no output bound. A record that ends in the next part waits
for it. A new query or a closed picker drops the stream, which ends `rg`.
`--no-messages` keeps the error of each unreadable file out of the output.

### The Walk Of The Command Line

The command-line completion of the path argument of `:e[dit]` reads the same
walk and the same ranking. The line asks for the walk when it first holds a path
argument. `:w <path>` and `:wq <path>` read them too. `:q` and a line number
start no walk. The parser owns the rule that names the commands that take a
path, so the parser and the
completion can never disagree about it.

One open command line asks for exactly one walk. Every later character of that
line asks for no second walk. A walk for each typed character would repeat the cost of the start,
so the completion never starts one.

The walk runs on the bounded worker service, and the event loop never waits for
it. The completion holds no file until the result arrives, so it offers no path
until then. A cancelled or timed out walk leaves it without a file, which is the
same usable state. See [`input-actions.md`](input-actions.md) and
[`responsiveness.md`](responsiveness.md).

One publication slot holds the walk of the command line. A newer command line
therefore cancels the walk of the line that it replaces, and the gate rejects
the obsolete result. A result that reaches a closed command line fills no list.

A completion key ranks the walk on the worker service too, because a walk has no
file bound. The line keeps its state until the rank answers. Each rank carries an
identity, and a newer key cancels the older rank in its own slot. An answer of an
older key, of a changed line, or of a closed line changes nothing. A host line
walks and ranks in one worker job.

The walk starts at the workspace root and reaches no file above it, so no
candidate leaves that root.

### Previews

The file picker and the search picker show the region around the selected line.
The preview of a loaded buffer needs no file read at all.

A newer query or a newer selection makes the older search and the older preview
obsolete. The publication gate rejects the obsolete result, and the picker
rejects it a second time from its visible state. See
[`responsiveness.md`](responsiveness.md).

A missing `rg` command is a normal state, not an error. kvim reports it once and
stays fully usable without the search picker.

A preview reports when its byte, line, or line-character bound clips the shown
text. The picker displays this report separately from candidate-list truncation.

The preview shows syntax-highlighted text. The terminal event loop runs no
parser, so one background analysis job produces the highlight after the preview
text arrives. The job carries the same preview key as its identity, and an
answer whose key no longer names the selection changes nothing. A preview that
still waits for its answer, and a preview of a file that no language adapter
serves, both paint plain text. The matched-line marker of a search preview
paints over the highlight. [`language-services.md`](language-services.md) owns
the analysis job. The same document owns the slot that the job shares with the
buffer highlight.

### Picker Bounds

[`large-files.md`](large-files.md#lists-and-floats) owns the rule: lists load rows while the user scrolls (D-046).
No picker has a candidate bound. Each list holds the rows that the user reached and one screen more.

The walk collects every file of the workspace. A worker ranks the files for each
query and returns the best rows, and the counter counts every file. The search
streams its matches in parts, as stated above. A list whose source omitted an
entry shows the note "some entries omitted". A walk, a search, a rank, and a
preview have no deadline: a newer key, a newer selection, or `Esc` stops them
(D-023). A query and a completion list have no size bound.

| Bound | Constant | Value | Rationale |
|---|---|---|---|
| Characters of one matched line | `PICKER_MATCH_CHARS_MAX` | 65,535 | The widest row that a terminal reports (`u16`). A longer line shows its start and a mark. |
| Bytes of one ignore file | `IGNORE_FILE_BYTES_MAX` | 20 MiB | The value is `LARGE_FILE_BYTES`, the bound of one text in memory (D-046). A larger file applies no rule, and the picker message names it. |
| Columns of one matched line | `RIPGREP_COLUMNS_MAX` | 65,535 | The value is `PICKER_MATCH_CHARS_MAX`. `rg --max-columns-preview` sends the start of a longer line instead of omitting it. |
| Part of one search | `RIPGREP_PART_BYTES` | 64 KiB | A buffer size, not a limit: what one full pipe of Linux holds. The output has no bound, because the user asks for each further part. |
| Characters of one preview line | `PREVIEW_LINE_CHARS_MAX` | 65,535 | The widest row that a terminal reports. The preview reads line by line to the end of the region, which holds the rows of the preview pane that the request carries, and clips each line. |
| Lines above the matched line | `PREVIEW_CONTEXT_LINES` | 8 | The reader sees the lines that lead to the match. |

The search runs through the process service of
[`responsiveness.md`](responsiveness.md), so `RuntimeLimits::processes` bounds
the running commands. One picker holds one candidate slot and one preview slot,
so it runs at most one search and one preview at a time.

## Supported Files

kvim loads regular UTF-8 files. It rejects a directory target, a device file, a
binary file, an unsupported encoding, and an oversized file. Each rejection has
a typed result and a clear message. See [`text-model.md`](text-model.md) for the
size limit and the encoding policy.
