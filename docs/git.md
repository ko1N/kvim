# Git

This document owns the Git dependency of kvim: the status read and the process
policy for every Git read.

## Scope

Kvim reads the repository. It never writes it. It has no stage, unstage, revert,
discard, or comment-persistence operation. Every Git command gives up optional
locks, so a read changes no file inside `.git`.

[`changes.md`](changes.md) owns the read of the committed text of one file and the
commit marks (D-045). That read follows the execution policy below. Its key
`Space gu` changes buffer lines only, so kvim still writes nothing to the repository.

`git` is the first external command of the first release beside `rg`,
`rust-analyzer`, and the clipboard command. It comes from the host platform.
[`architecture.md`](architecture.md) owns the packaging rule for an external
command. A host without `git` keeps a fully usable editor.

## Execution Policy

One `GitExecutionPolicy` builds every Git command without a shell. It sets the
canonical `WorktreeRoot` as the explicit working directory. It never reads or
changes the process current directory.

The policy disables optional locks, external diff, text conversion, pagers,
prompts, filesystem monitors, and hooks. It also drops every inherited helper
variable that names a program. It also drops every one that redirects the read
to another repository, another index, another attribute source, or another
configuration. Command-line configuration outranks the repository and the host.
With the three rules below, neither can start another program during a Git read.

### No Filter

Kvim runs no filter program (D-013). No Git option turns every filter driver
off, and `.git/info/attributes` outranks every attribute source that the command
line can name. A read therefore lists the configuration first:

```
git config --list -z
```

Every `filter.<name>` section of that answer, from every file and include, gets
these overrides for the commands that follow:

```
filter.<name>.clean=      filter.<name>.smudge=
filter.<name>.process=    filter.<name>.required=false
```

A name takes `-c`. Git splits that argument at its first `=`, so a name that
holds `=` takes `--config-env` instead. A Git release before 2.31 does not know
that option, so it refuses the read and runs nothing.

The listing includes the system file, which every other read excludes. The
listing runs no program, and a driver of that file then counts for its files.

One gap stays. The listing and the reads are separate processes. A program that
adds a driver to the configuration between them, such as `git lfs install`, can
have that driver run once. A repository that does not change during the read has
no such gap.

### No Transport

A partial clone fetches a missing object during a read, through a program that
the repository can name, such as `remote.<name>.uploadpack`. Each command sets
two variables:

| Variable | Effect |
|---|---|
| `GIT_NO_LAZY_FETCH=1` | Git starts no fetch. Git 2.39.4 obeys it, and Git 2.39.3 does not. |
| `GIT_ALLOW_PROTOCOL=` | An empty list allows no transport. An older Git starts the fetch, and the fetch refuses every transport. No configuration outranks the list. |

A read that needs a missing object fails as a normal failure.

### No Submodule

A submodule has its own configuration, so its filter drivers are not in the
listing. Git therefore never enters one. Every status command carries
`--ignore-submodules=dirty`, and Git compares only the commit of a submodule.

Kvim reads each populated submodule itself (D-025), and also each nested one.
A submodule is populated when its directory holds a `.git` entry. Each one gets
up to five commands with the complete policy above:

```
git -C <path> rev-parse --show-toplevel
git -C <path> --work-tree=. config --list -z
git -C <path> --work-tree=. ls-files --stage -z -- .
git -C <path> --work-tree=. check-attr -z --stdin filter
git -C <path> --work-tree=. status --porcelain=v2 -z --ignored=no \
    --untracked-files=normal --ignore-submodules=dirty -- .
```

`-C` changes the directory inside Git, so a directory that disappears during the
read is a refusal of Git and not a missing command.

The first command proves which repository and which worktree Git reads. Kvim
continues only while the answer is exactly the directory of the submodule. It
stops at an invalid `.git` directory, where Git would read the repository above.
It also stops at a `core.worktree` setting or a symbolic link that names another
place. Git applies its ownership rule (`safe.directory`) to this command. So a
repository of another user stops here too, although plain `git status` reads
such a submodule. Every later command names `--work-tree=.`, so a setting that
changes during the read cannot move the read out of the submodule.

The Git directory of a submodule can lie anywhere. It lies outside the workspace
whenever the workspace root sits below the top level of its repository. The
protection does not depend on its place.

The walk needs no limit of its own. Each nested path is longer than the path
above it, so the path bounds of a worktree entry bound the depth. The first
command stops at a symbolic link, so no cycle exists.

The result of one submodule covers every submodule below it:

| Finding | Result |
|---|---|
| A tracked change, a staged change, a conflict, or an untracked file | changed |
| Only a change of a filtered file in the working tree, or a read that failed or stopped | unconfirmed |
| A filtered file, and Git reports no change | filtered |
| None of the above | clean |

The first finding that applies in this order wins. The changed records are the
records that make plain `git status` report a submodule as modified. Kvim reads
untracked files whatever the submodule configuration says. It also reads them
whatever `submodule.<name>.ignore`, `diff.ignoreSubmodules`, or `.gitmodules`
say about the submodule.

Kvim classifies failures through typed outcomes, exit status, or stable Git
codes. It never inspects error text.

## The Status Read

The editor never runs `git` on the terminal event loop. The file-tree sidebar
builds one request, the event loop hands it to the bounded process service, and
the typed snapshot returns through one transition. See
[`responsiveness.md`](responsiveness.md).

One read runs up to five commands, one after the other, and then the commands of
[each populated submodule](#no-submodule). A repository without a populated
submodule runs no further process. The `-z` record format
always names a path against the top level of the repository, and that top level
can sit above the workspace root. The first command therefore asks Git where the
root sits inside its repository. The next commands find what the read cannot
check, and the last one of these collects the records:

```
git rev-parse --show-prefix
git config --list -z
git ls-files --stage -z -- .
git check-attr -z --stdin filter
git status --porcelain=v2 -z --branch --no-ahead-behind \
    --ignored=traditional --untracked-files=normal \
    --ignore-submodules=dirty -- .
```

Every command carries the execution policy above. `git check-attr` runs only
while one driver names a `clean` or `process` command or is required. It reads
the path of every tracked regular file and starts no filter.

Each argument of the status command answers one requirement:

| Argument | Reason |
|---|---|
| `--porcelain=v2` | The format is stable for machines and names both halves of one change. |
| `-z` | Records are NUL separated, so a name with a space, a quote, or a line break stays one entry. |
| `--branch` | The header `# branch.oid` names the commit of `HEAD`, which the commit marks read against. |
| `--no-ahead-behind` | The header counts no commits against the upstream, which would walk the history. |
| `--ignored=traditional` | Git names one ignored directory instead of every file below it. |
| `--untracked-files=normal` | Git collapses an untracked directory the same way. The ignored mode above collapses only while this mode does. |
| `--ignore-submodules=dirty` | Git starts no command inside a submodule. |
| `-- .` | The pathspec keeps the report inside the workspace root, and the separator keeps a root that starts with a hyphen a path. |

The snapshot publishes once, after the last submodule. A first snapshot without
the submodules would change their marks for a moment at each refresh. A newer
request replaces the complete read, also between two submodules.

Git runs with the canonical worktree root as its explicit working directory.
Kvim inspects no directory above that root: the reported prefix answers the one
question that the record paths need. The publication subtracts that prefix,
drops every record that does not start with it, and converts the remainder to a
validated `WorktreeRelativePath`. The snapshot therefore names only contained
entries.

Git reports a directory outside a repository through its exit code. No branch of
kvim reads the message text of `git`, of any other command, or of any error.

## The Committed Text

The commit marks of [`changes.md`](changes.md) compare a buffer with the text of
its file at `HEAD`. One read names the object by the commit of the last status
snapshot, so the text and the commit agree:

```
git cat-file --batch        (standard input: <commit>:./<path>)
```

The command carries the execution policy. `cat-file` converts no content without
`--filters`, so it starts no filter (D-013). `./` names the path below the
worktree root, which can sit below the top level of the repository. The answer
`missing` means a new file, which the marks show as added as a whole. A tree or
a submodule gives no marks. A path with a line break cannot be named on the
batch input, so it gets no marks. An unborn `HEAD` needs no read: every file is
new. A refused read, which includes a root outside a repository, shows no mark
and reports nothing.

## The Recorded State

`GitStatus` names the state of one entry:

| State | Meaning | Mark |
|---|---|---|
| `Staged` | The index holds a change that the last commit does not hold. | `■` |
| `Modified` | The working tree holds a change that the index does not hold. | `●` |
| `StagedAndModified` | The index and the working tree each hold a change. | `◆` |
| `Untracked` | The repository tracks no entry of this path. | `□` |
| `Ignored` | The Git ignore rules name the entry. | `☑` |
| `NotChecked` | Kvim does not know whether the working tree holds a change. | `?` |
| `Conflicted` | The entry holds an unresolved merge conflict. | `▲` |

Git records the staged half and the worktree half of one change separately, and
both halves can hold a change at one time. The combined state is therefore one
variant, never two flags. So no value of the editor can report a change of a
half that Git did not report.

`NotChecked` covers two cases:

- A tracked regular file whose `filter` attribute names a driver that converts
  content. It takes this state whether Git reports a change or not (D-013). It
  also replaces a staged state, because one row holds one mark. A conflict and a
  removal stay, because Git sees them without reading content.
- A populated submodule whose [guarded read](#no-submodule) ends as filtered or
  unconfirmed, and that Git reports as unchanged.

A submodule whose guarded read finds a change takes `Modified`. A moved or
staged commit keeps its own state and combines with it. The tree marks the
submodule itself. It marks no entry below it, because the records of the outer
repository name none.

A filter attribute without a configured driver converts nothing, so such a file
keeps the state that Git reports.

The variants rise by severity, so a comparison ranks two states the way a reader
ranks them. The marks are presentation data beside the icon table. So `kvim-tui`
owns the glyphs and the theme owns every color. [`files.md`](files.md) owns the
icon table and the row layout.

## The Roll-Up

A directory carries the state of the entries below it, so a collapsed directory
still reports a change. The roll-up is one pure function over the parsed
records:

- Every reported entry merges its state into each directory above it, up to the
  workspace root.
- A conflict wins over every other state.
- `NotChecked` wins only over `Ignored`, so a directory with no other change
  below it does not read as unchanged.
- A staged half and a worktree half combine into `StagedAndModified`, so a
  directory that holds staged work and unstaged work reports both.
- An ignored entry never reaches the directories above it. An ordinary
  repository ignores its build directory, and that directory must not make the
  whole workspace read as ignored.

A collapsed directory record, which Git closes with a separator, covers the
directory itself and every entry below it. An entry inside an ignored or an
untracked directory therefore reports the state of that directory, even though
Git named no record for it.

## Ignored Entries

`--ignored=matching` lists every ignored file. One Rust workspace holds tens of
thousands of files under `target`. So that mode would cost a very large listing
for one directory that the reader already knows about.

kvim uses `--ignored=traditional` instead. Git then names the ignored
*directory* once, and kvim inherits that state down the subtree. The cost of one
ignored build directory is one record. An ignored file inside a directory that
is not ignored still receives its own record, and that set is small.

The limit of this choice: kvim learns nothing about an ignored file below an
ignored directory that Git did not name. It does not need to, because the
inherited state already answers every row.

## Ignored Entries And The Generated Names

The file tree already dims a fixed list of names as generated content:
`.direnv`, `.git`, `__pycache__`, `node_modules`, and `target`. That list is
presentation data and explicitly not a Git rule. See [`files.md`](files.md).

The two rules **extend** each other and never disagree. An entry that Git
ignores takes the same row state as a generated name, so both dim in exactly one
way. The fixed list stays the answer for a workspace that is no repository and
for a host without `git`. It also stays the answer for the time before the first
status read answers. An ignored entry additionally carries the `☑` mark, which
the fixed list never adds, so the reader can still tell which rule spoke.

## Refresh

kvim reads the repository state after a save, after a workspace mutation, after
a workspace-watch burst, and on the tree refresh command. It uses no timer,
because the renderer draws only after a visible state change and runs no
unconditional frame loop.

One read runs at a time. The sidebar holds one queued request, so a newer
trigger replaces a request that did not start yet. A trigger during a read does
not start that read again. One read takes several commands, and more for each
submodule. Continuous file events, for example from a build, arrive faster than
one read. So a restart at each event would keep the marks old without an end.
The read that runs finishes and publishes its marks. One further read then
follows it, whatever the number of triggers during the first one. The marks are
therefore at most one read behind the newest event. The publication gate rejects
the result of an obsolete read. The sidebar rejects a snapshot a second time
from its visible state, by the workspace root that the snapshot names.

## Failure

Every failure is a normal state. The tree keeps every row, every key, and the
marks of the last successful read.

| Failure | Behavior |
|---|---|
| The host holds no `git` command. | The editor names it once for each session and shows no mark. |
| The directory is inside no repository. | The editor shows no mark and reports nothing. |
| The read was cancelled, passed its deadline, or passed its output or input bound. | The editor keeps the marks of the last successful read and reports nothing. |
| One command of a submodule was refused by Git, passed its deadline, or passed its output or input bound. | The read continues. That submodule is unconfirmed. |
| The submission was refused. | The same as above. The next trigger asks again. |

## Bounds

| Bound | Constant | Value | Rationale |
|---|---|---|---|
| Output of the status and the driver listings | `OutputBound::Unbounded` | none | One record for each changed path: the size follows the index that Git itself holds, so no mark is missing. |
| Output of the tracked and attribute listings | `OutputBound::Unbounded` | none | Both name every tracked file, so their size follows the repository. |
| Output of one submodule command after the first | `OutputBound::Unbounded` | none | The listing follows the submodule. |
| Output of the prefix read | `GIT_PREFIX_OUTPUT_BYTES_MAX` | `WORKTREE_PATH_BYTES_MAX` + 1 | The answer is one line: a suffix of the worktree root. |
| Output of one committed text | `CommittedTextRequest` | `files.large_file_bytes` and one header line | The large-file threshold. A longer text gives no marks (`docs/changes.md`). |
| Deadline of one status command | none | none | A newer request, `Ctrl-C`, or the exit ends the read (D-023). |

The parser is pure and defensive. It drops a record that names no known type and
a record with too few fields. It drops a record whose path holds a root
component or a parent step and a record whose path leaves the workspace root. It
drops the last record when the output bound stopped inside it. A malformed
record is never a panic.

## Tests

Two kinds of test cover this boundary, and each proves what the other cannot.

Most tests drive the pure parser with recorded `git status --porcelain=v2 -z`
bytes. They are deterministic, they need no external command, and they cover
every record type, every malformed shape, and every bound.

A small set runs the real command end to end through the bounded process
service. Only a real invocation proves that the flags are right. A recorded
output cannot show that `--ignored=traditional` still names one directory
instead of every file below it. It cannot show that `--porcelain=v2` still
writes the format that the parser reads. Three facts need one real read each:
every state of one repository, explicit worktree-root execution, and a directory
that is no repository.

`TempRepository` in the `test-support` module of `kvim-workspace` builds each
such repository. The development shell and the build sandbox both provide `git`,
so these tests run everywhere the test suite runs.

A test must never pass or fail by the configuration of the host, which
[`architecture.md`](architecture.md) binds. Three rules hold:

-  Every setup command states its own author, because the build sandbox names
  none. It neutralizes the system file and the global file through the
  environment of the child.
-  Every repository sets its own empty `core.excludesFile`. The status read runs
  through the process service and inherits the settings of the editor, not those
  of the setup commands. So only a value inside the repository can keep a global
  ignore file of the developer out of the result. The local value wins over
  every other one.
- Every repository names its initial branch, so a Git release that changes its
  own default changes no result.
