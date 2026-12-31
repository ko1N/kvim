# Responsiveness

## Ownership

`kvim-runtime` owns reusable bounded scheduling, cancellation, deadlines, and
result delivery. `kvim-embed` owns facade-facing readiness, completion,
application, private executor capacity, and shutdown values for one high-level
editor. The host event loop owns terminal state and applies facade outcomes.
The standalone `kvim` binary owns the terminal event loop.

## Event Loop

No host or terminal event loop may run:

- filesystem reads, writes, or directory scans,
- external processes, including ripgrep, a language server, and a formatter,
- Git commands,
- Language Server Protocol (LSP) requests or responses,
- Tree-sitter parsing or highlighting,
- formatting,
- clipboard reads or writes that can block,
- any other blocking or unbounded work.

An event loop resolves input, applies pure state transitions, applies completed
typed results, and renders after a visible state change. An embedded host supplies
resolved input. The standalone binary also normalizes terminal events.

Do not use an unconditional frame loop. A terminal event, a resize, an expired
deadline, or an accepted background result requests a render.

### Time-Driven Transitions

The elapsed time alone drives three state changes: the which-key overlay, the
notification overlay, and the notice of a wait. The session reports the earliest
elapsed time of the three, and the loop wakes for it.

The loop passes that same elapsed time into every entry point of the session,
so the session reads no clock. The editor log stamps every entry with it, and
the log drives no transition of its own. [`windows.md`](windows.md) owns the
log.

The notification overlay advances its spinner one frame for each frame interval,
and it removes a finished item after its lifetime.
[`language-services.md`](language-services.md) owns that overlay. It runs no
frame loop. It reports a time only while it holds a running item or a finished
item. Every transition that it performs leaves a strictly later time behind.

Two rules keep that path safe:

- Report a time only when a transition can consume it. A reported time that no
  transition clears would keep the loop out of its wait forever, and the editor
  would stop serving input. The overlay therefore reports no time while the
  pending sequence holds no key. The rows list the keys that follow a sequence,
  and a pending count alone shows no overlay.
- Run at most one catch-up transition for each reported time. The loop records
  the time that it already served. A transition that leaves the same time behind
  never runs twice, so the loop always returns to waiting for an event. The rule
  bounds the failure, whatever produced the unclearable time.

Every submission loop of the event loop is bounded by a named constant. So a
queue that offers the same work again can never hold the loop.

### Request Dispatch

One iteration hands every queued request to the service that runs it before the
loop waits again. One submission can queue the work of another owner: a
formatting request that no language server accepts completes the save that
waited for it. The dispatch therefore repeats inside a named bound. A request
that stayed in its outbox would reach its service only after the next terminal
event. The user would see the result of a command follow an unrelated key.

A refused submission is a state change like any other. It names its state on the
message line, so the dispatch reports its own redraw request and the frame
follows it. Every transition that changes a painted value must report that
change, including a transition that runs outside a terminal event. A dropped
redraw request leaves the changed message, marker, or overlay off the screen
until an unrelated event paints the next frame.

## Bounded Work

Run external commands through a bounded and cancellable process spawner. Run
processor-bound work through a bounded worker spawner. `WorktreeEditor` owns
these spawners on its private executor. `WorktreeCapacity` bounds result,
process, worker, and event capacity for each editor.

Submission never waits for capacity. When no permit or result slot is available,
submission returns a typed saturated result immediately. The event loop then
keeps the previous visible state and reports the saturated state. This keeps the
event loop free from backpressure waits.

Each service owns its permits until the work and the result delivery finish.
Creating another client of a service does not create more capacity.

The worker spawner accepts two kinds of job. An optional job changes no durable
state, so a cancellation or deadline drops it and the caller keeps its previous
visible state. A committing job can change durable state. File save, workspace
mutation, and recovery checkpoint work use committing jobs. For the current
blocking-worker API, starting its closure is the explicit commit point. Before
that point, cancellation or a deadline aborts a queued closure. A shutdown never
does, because kvim awaits each accepted write (D-023). If the closure
already started, Tokio cannot stop it, so the runtime waits for its actual
result. The job keeps its result reservation and tracked task until publication,
unless the caller [abandons](#abandoned-work) it.
Shutdown remains bounded through the must-use drain, which a host can wait on
again after its own shutdown deadline. See [Mandatory Event
Delivery](#mandatory-event-delivery).

### Runtime Bounds

The `runtime` module names each bound as one constant. The constant and the row
below must always agree.

| Bound | Constant | Value | Rationale |
|---|---|---|---|
| Result queue | none | unbounded | A result exists only for a request that holds a worker or process permit, so the permits bound the results that wait. A streamed command adds one event for each part that its consumer asked for. |
| Process concurrency | `RuntimeLimits::processes` | `parallelism()` by default | The host sets the count. The default is the detected parallelism, with one as the fallback. |
| Worker concurrency | `RuntimeLimits::workers` | `parallelism()` by default | The host sets the count. The Tokio `max_blocking_threads` of the host is the sum of the worker counts and `WATCH_BLOCKING_THREADS`. |
| Process input and output | `OutputBound` of `ProcessRequest` | set by each caller | Each caller states a byte bound for standard output and one for standard error, or `Unbounded` for a listing whose size follows the repository. The count is per stream. |
| Process and worker deadlines | `None` by default | none | Only the user or a newer request ends a run, unless a caller has an anchored value (D-022, D-023). |
| File operations that wait | the `Waiting` type and `WAITING_WRITES_MAX` | 1 blocking operation and 2 writes | A structural bound, not a tunable limit: input waits behind the blocking operation. One plain write waits, and one closing save that `Ctrl-C` released. [`files.md`](files.md#file-operations) owns the rule (D-017). |
| Notice of a wait | `WAIT_NOTICE_DELAY` | 1 s | After this time the message line names what kvim waits for. The user agreed this value (D-023). |
| Held input | `HELD_INPUTS_MAX` | 16,380 inputs | Input waits for a clipboard read, a file load, or a closing save. The value is the typeahead of Neovim (4 * 0xfff), and one input is at least one byte, so kvim never holds less than Neovim (D-017). The held pastes also stay within the byte limit of one file, because more text than one buffer holds can never land. |

kvim uses a smaller process-output maximum than ReviewGraph. ReviewGraph allows
129 MiB for large Git output. kvim edits bounded files and never captures a
repository-sized result.

A caller may set its own output limit and its own deadline for one request,
inside the maximum values above. The external formatter of
[`language-services.md`](language-services.md) names a larger output limit than
the default, because it reads back a complete document. The process output limit
counts standard output and standard error together, so a noisy standard error
cannot double the captured bytes.

A request also names what happens above its output limit (D-034). The default
`OutputOverflow::Fail` ends the request with `RuntimeError::OutputLimit`,
because a formatted document or a clipboard text is only correct as a whole.
`OutputOverflow::KeepPrefix` keeps the bytes up to the limit, stops the command,
and sets `ProcessOutput::truncated`. The search picker uses it, because the
first matches are useful alone.

A streamed command returns its standard output in parts (D-046). The runtime
reads one part and waits until the consumer asks for it. The pipe then fills,
and the full pipe stops the command. So a streamed list needs no output bound.
`Runtime::submit_streamed_process` starts it, and `PartDemand::ask_next` asks
for the next part. A cancellation ends the command also while it waits.
A consumer that drops its `PartDemand` ends the command too, so a closed list stops its process.

[`files.md`](files.md) owns picker, file, tree, and workspace-watch limits.
[`language-services.md`](language-services.md) owns analysis and protocol
limits.

The workspace watcher is the one background service that produces a stream
instead of a result for one request. It needs no publication gate, because no
burst replaces another one: every burst names its own change. It owns the same
duties as every other service. Its platform callback and its coalescing task run
beside the event loop. Its queues are bounded. A full queue drops events and
reports the drop instead of growing.

The watcher performs one filesystem read of its own, for its registration. It
walks the workspace once and adds one watch for each directory that it keeps.
The walk skips every generated directory name, so it reads no build output
directory and no repository database. The walk is bounded by directories, by
depth, and by the entries of one directory. [`files.md`](files.md) owns that
rule and its bounds.

That walk runs after the first frame. The start of the watcher places no watch
and reads no directory. It hands the root to the coalescing task, and that task
performs the walk on a blocking thread. The event loop draws its first frame
while the walk runs, so no workspace delays that frame.

No watch covers the window between the first frame and the completed
registration. The coalescing task therefore publishes one burst of `Dropped` as
it opens its stream, which asks the sidebar to read every expanded directory
again. A change inside the window reaches the editor through that read, so the
deferred registration loses no change. [`files.md`](files.md) owns the rule.

That opening burst also carries the coverage of the registration. A registration
that covers a part of the workspace therefore reports itself with the first
published value. The editor shows that report on the next frame. The report
needs no second mechanism and no second frame. Every later batch reports its own
coverage with the burst of the same window. [`files.md`](files.md) owns the rule
and the once-for-each-session limit of that report.

The watcher performs one further read for each burst. A watch covers one
directory alone, so a directory that appeared after the last walk needs its own
watch. The coalescing task reads every directory that the burst names, walks
each new subtree, and adds the new watches in one batch. It performs that work
beside the event loop, on a blocking thread, and the event loop performs no
watch call. The read follows the same rules as the walk at start. The task skips
a directory that already carries a watch. So one burst reads only the
directories that it names and the new subtrees below them.

## Limit Relations

Some limits only make sense together. Their crates cannot import each other, so
one test reads them all.

The test `limit_relations` of `kvim-embed` checks these relations:

- One text bound holds for the buffer, the file, the recovery text, the ignore
  file, and the document that a language server reads.
- A copy and a register hold that bound and the two bytes of one CRLF ending.
- A recovery record holds the largest text and the longest path.
- The path depth follows from the path bytes, because a component takes two
  bytes at least.
- The pending keys equal the longest key sequence of the keymap.
- One protocol message holds one document with every byte escaped.
- The blocking threads of the executor cover every worker permit.

A limit moves with its relation, or the test fails (D-022).

## Request Identity And Publication

Each request carries editor instance identity and `BufferId` where applicable.
Text-derived work also carries one `BufferRevision`, which combines the
replacement generation and edit version. Analysis and syntax reuse, external
and server formatting, diagnostics, hover, definition, language
synchronization, reload checks, and saves use this
complete identity. The one analysis request that reads no buffer is the
highlight of a picker preview. It carries the preview key of its row as its
complete identity, and it shares the analysis slot with the buffer highlight.
See [`language-services.md`](language-services.md). LSP requests also carry
project and server identity. A newer request for the same slot makes an older
request obsolete. Instance identity is validated before
result application in every build profile. A wrong-instance result returns a
typed rejection and cannot mutate state, advance a clock, or release another
editor reservation.

A publication gate stores only the newest request identity for each slot. The
owner check runs before elapsed-time advancement and before the publication
gate or result payload is touched. A rejected facade completion remains owned
by `WorktreeApplyError`. The host recovers it with `into_completion` and routes
it to the `WorktreeInstanceId` that produced it. Legacy direct driver
operations reject a mismatched `Session` with `DriverError::WrongInstance`
before dispatch, application, shutdown, or drain processing starts.

The event loop checks the gate before it applies a result. The gate does not
mutate visible state. It rejects an obsolete picker result, preview result,
completion result, analysis result, formatting result, or language-server
result.

Obsolete work may finish its cleanup. Its result must not change visible state
and must not populate a cache for a newer request.

Build a fallible state change outside live state. Validate the complete
candidate. Apply it on the event loop as one transition. Cancellation, timeout,
worker failure, saturation, or invalid output leaves the previous valid state
usable.

## Mandatory Event Delivery

Optional results can coalesce or return a typed saturated outcome. A mandatory
event after a durable side effect must not be lost.

An editor driver reserves bounded outbox capacity before it accepts a save or a
workspace mutation. Saturation refuses the operation before it starts. Accepted
work follows `Reserved -> Running -> Committed -> Published`.

Cancellation can stop work before commit. A deadline can stop work only before
commit begins. Starting the current blocking committing closure is its commit
point. The runtime can abort the closure while Tokio still has it queued. Once
the closure starts, the operation owns its reservation until it publishes its
actual `Committed`, `Unchanged`, or `Indeterminate` outcome. It must not report
timeout, cancellation, or shutdown completion while durable state can still
change. Failure before commit releases the reservation.

A successful write or workspace mutation publishes its typed event. An
`Indeterminate` filesystem result publishes a typed reconciliation-required
event through the same mandatory reservation. This event states that disk
changed or might have changed without claiming a proven commit.

`Unchanged` releases the reservation only when the operation proves no durable
target changed. The result report preserves the primary source and every
bounded restoration or cleanup source.

Recovery checkpoints run on a dedicated committing worker lane. Its result
queue is unbounded, and its workers bound the results that wait. It runs at most
`parallelism()` checkpoint workers and has process capacity one,
although checkpoint work starts no process. Checkpoints do not reserve facade
event capacity because they do not publish a durable host event for every edit.
Each file-backed buffer has one active job and one newest pending job. Every
accepted revision-changing edit queues immediately, and a newer revision
replaces only the pending text. A job also moves records after a rename, runs
one host decision, and releases the lock of a closed buffer (D-018, D-019). The
lane validates editor instance and buffer identity before it publishes any
result. A failed, saturated, or timed-out job keeps the newest recoverable state
and reports one bounded failure. The open worker takes the lock of a new
buffer. Ordinary
open and save work uses separate lanes and does not wait behind recovery.

The visible-state owner handles indeterminate results before it applies staged
state. It keeps a save dirty. It withholds mutation path updates. It then queues
bounded reload checks and tree reads through the normal file and workspace
outboxes.

These reconciliation requests use optional result capacity because the
mandatory outcome is already recorded. A later read alone can establish
agreement.

`RedrawRequested` uses one coalesced latch. The component event queue has no
fixed size, and it never silently drops the oldest or newest event.
[`embedding.md`](embedding.md) owns the complete event lifecycle.

### Recorded Outcomes

A background job that changes no visible state reports nothing on the message
line. A user then reads no cause for a file that lost its highlighting, or for a
path completion that stayed empty. The editor therefore records a selected set
of these outcomes in the editor log. The document [`windows.md`](windows.md)
owns the log, the entry shape, and the rule that collapses a repeated report.

The editor records these outcomes:

| Job | Outcome | Severity |
|---|---|---|
| `analysis` | A newer buffer revision displaced the result. | `Info` |
| `analysis` | The worker service accepted no job. | `Warning` |
| `analysis` | The job was cancelled, passed its deadline, or failed. | `Info` or `Warning` |
| `analysis` | The adapter passed a bound, or returned no usable result. | `Warning` |
| `walk` | The walk was cancelled, passed its deadline, or failed. | `Info` or `Warning` |
| `formatter` | A newer buffer revision displaced the answer. | `Info` |

A cancelled job carries the `Info` severity, because a newer request in the
same slot cancels the older one and that is a normal state. Every other outcome
carries `Warning`.

The editor records the obsolete result of one slot alone, and that slot is the
analysis slot. It records the buffer highlight of that slot alone. The log
compares one report with its newest entry alone, so two obsolete kinds that
alternate cost two entries for each keystroke. That pair would fill the log and
remove every earlier report. The picker, the preview, the preview highlight, and
the path completion also reject an obsolete result, and the editor records none
of the four.

The editor records no outcome that already reaches the message line. The
formatter that the host does not hold, the formatter that refused a document,
and the missing `git` command all reach it. So the `MESSAGE` entry beside them
already holds the report. The editor also records no failed Git status read.
That failure names a directory outside a repository and a timeout with one
value. Such an entry would name no outcome that a reader can act on.

## Buffer Search

[`large-files.md`](large-files.md#residency) owns the target: a search of far text runs on a worker (D-046).

The search keeps no list of matches, as in Neovim. An edit therefore costs no
search work, and no bound hides a match.

- A frame reads the matches of the lines that each window shows.
- `/`, `n`, and `N` read the lines from the cursor to the next match and stop
  there. They read the complete text one time only when no nearer match exists.
- A count reads the text at most three times. When the moves arrive at their
  first match again, the number of matches is known, and each complete round
  drops out.

The move runs on the event loop, as in Neovim. Its longest case is one pass
over a text of the file limit. The plan for large files moves that pass to a
worker, or lets `Ctrl-C` stop it.

## Latency Budgets

- Process one terminal event and its pure state transition within 8 ms at p95.
- Build and render one terminal frame within 16 ms at p95.
- Never stall the event loop above 50 ms.
- Never wait for worker capacity or result-queue capacity on the event loop.
- Publish cancellation promptly. Check cancellation before and after blocking
  work.

A background operation that cannot meet its deadline returns a typed timeout
result. The previous visible state stays usable.

## Waiting For Slow Work

These have no deadline:

- a file open, a reload, and a check of the loaded files
- a save and a tree change that started
- an external formatter
- a definition, a hover, and a diagnostic pull

These run until they end, until the user presses `Ctrl-C`, or until a newer
request replaces them (D-023). A pull has no notice and no `Ctrl-C`; a newer text
replaces it. The other deadlines stay. They cover the workspace mutation,
recovery checkpoint, picker, completion, analysis, and host probe jobs. They also
cover each other external program, and the handshake, format, and shutdown of a
language server. A clipboard read keeps its 10 seconds.

After `WAIT_NOTICE_DELAY` the message line names what kvim waits for. The notice
ends with the wait. It does not replace an error that no key followed. The
session reads no clock, so the time counts from the elapsed time of the host.
The notice names `Ctrl-C` only while the key ends that work.

| Wait | Notice | Effect of `Ctrl-C` |
|---|---|---|
| Open or reload that input waits for | `opening <name>; Ctrl-C stops waiting` or `reading <name>; …` | The result is dropped, and the window keeps its buffer. A save that waits still runs. |
| Check of the loaded files that something waits for | `checking the open files; Ctrl-C stops waiting` | The check is dropped. |
| Format before a save | `formatting <name>; Ctrl-C saves without the format` | The formatter ends. The save writes the unformatted text and keeps its close, as in Neovim. |
| Tree change that input waits for | `renaming <name>; Ctrl-C stops waiting`, also with `creating`, `deleting`, `copying`, or `moving` | The keys go on, and opens, closes, and quits that wait are dropped. The change goes on, and its result still applies. |
| Tree change that only a later save waits for | `still renaming <name>` | None. The key keeps its meaning. |
| Tree change and a save after which the editor would end | `renaming <name>; Ctrl-C quits without waiting` | The editor ends at once (D-024). |
| Paste | `reading the clipboard; Ctrl-C stops waiting` | The clipboard read ends, and the paste changes nothing. |
| Save that nothing waits for, such as `:w` | `still saving <name>` | None. The key keeps its meaning. |
| Save that a close waits for | `saving <name>; Ctrl-C stops waiting` | The close is dropped, and the write goes on. A later save waits behind it. |
| Save after which the editor would end | `saving <name>; Ctrl-C quits without waiting` | The editor ends at once (D-024). |
| Definition or hover | `waiting for <server>; Ctrl-C stops waiting` | The question is withdrawn, and the message line says `stopped waiting for <server>`. |

`Ctrl-C` never waits behind [held input](input-actions.md#held-input), and it
drops the held input. A visible question keeps its own `Ctrl-C`. A definition
or hover question holds no key, so every key runs at once while it waits. The
notice names it only while no other wait is shown.
[`input-actions.md`](input-actions.md#ctrl-c-while-kvim-waits) owns the key in
each mode. A host that resolves its own keys calls `stop_waiting`.

A quit that ends the editor during a save still refuses a modified buffer that
the quit would not save. The quit keeps the recovery record of each buffer whose
save has no confirmed outcome. The editor reports each such save, and for a
write in place the path of the backup copy.

### Abandoned Work

No program can end a thread that waits inside a system call. After `Ctrl-C` the
driver therefore abandons the file job with `PublicationGate::abandon_slot`. The
runtime frees the worker slot and stops the tracking of the thread, so the
thread delays no later request and no shutdown. Its late result never reaches
the editor. A hung thread costs its stack and the data that it holds. It does so
until the system call returns or the process ends. kvim sets no bound on the
count. Each one needs its own `Ctrl-C`.

## Shutdown

The standalone binary shuts down through the driver of its own editor, so both
paths run the same order:

1. Stop the workspace watcher, so it queues no further directory read.
2. Reject new work.
3. Cancel all owned work.
4. Wait for accepted tasks to finish ordered cleanup and committed recovery checkpoint writes.

The runtime waits for processes and for committing jobs. It does not wait for a
job that commits nothing. It also waits for an accepted committing job that did
not start yet, and it never cancels one (D-023). `RequestHandle::cancel`, a
deadline, and `RequestHandle::abandon` still stop such a job before its commit.
A cancelled parent token stops it only while the runtime runs. A save that the
driver did not take yet is not accepted, so the exit does not write it.

The standalone binary restores the terminal first, and then it waits for the
writes without a deadline. After `WAIT_NOTICE_DELAY` it prints
`kvim: finishing writes; Ctrl-C quits without waiting`. `Ctrl-C` or `SIGTERM`
ends that wait, also after a first `SIGHUP`. `SIGHUP` never ends it, because a
closed terminal can send that signal more than once.

### The Report Of Unconfirmed Writes

The report names each requested save and tree change that is not confirmed after
the last wait (D-024). It holds the same lines for each way the editor ends. The
session collects them before the shutdown, and the worker of each write records
its end. The report omits a write that finished during the wait.

| State of the save | Line |
|---|---|
| The write runs, or its end is unknown | `kvim: cannot confirm the save of <path>` |
| The write never started, or changed nothing | `kvim: <path> is not saved` |

| State of the tree change | Line |
|---|---|
| The change runs, or its end is unknown | `kvim: cannot confirm that <path> was renamed` |
| The change never started, or changed nothing | `kvim: <path> was not renamed` |

The last word is `renamed`, `deleted`, `copied`, `moved`, or `created`. The path
is that of the first entry of the change.

A save line adds `; kvim keeps your text for recovery` while a recovery record holds
the text. A running write in place adds `; the old text is in <backup>`. A
modified buffer whose save the user never requested has no line. Its recovery
record keeps its text after a termination signal.

### Exit Status

The standalone binary ends with status 0 when each requested write is confirmed.
It ends with the failure status 1 when the report has a line, so a caller such
as `git commit` stops. It prints no further line for that status. An error of
the editor also ends with status 1.

The recovery checkpoint drain retains at most one active and one newest pending
revision for each file-backed buffer. It completes accepted writes before
shutdown reports completion. A deadline returns the existing bounded drain,
which keeps the committing worker and its current records alive until it
finishes.

The drain has no bound on its attempts, because each of its waits ends through
an event of the recovery lane. After a refused submission it waits for a free
worker or for the next result, and it never submits again without such a wait.
A host with one thread therefore keeps control during the drain. The drain ends
when no buffer holds a record that waits or runs. A record that failed stays
paused, so it does not keep the drain alive.

A file request and the walk of a command-line completion follow the same rule.
The driver submits them only while a worker is free. Every worker may be busy,
for example with the startup scans of a small worker count. Then the request
stays queued in the editor, and `EditorDriver::recv` also waits for a free
worker. The wait ends when a job ends, so the driver never retries without it.
The host dispatches after every applied result, and that dispatch submits the
request. An embedded host therefore never waits for an open or a completion that
the editor refused, also with one worker. A request of another kind keeps the
saturated report that this section describes.

The watcher, the language services, and the runtime each end through one
consuming operation, so no caller can submit after it. The coalescing task of
the watcher owns the platform watcher, so the shutdown cancels that task and
waits for it. The task drops the platform watcher as it ends, which ends the
platform callback thread. The shutdown therefore returns only after no further
event can reach the task.

A shutdown during the registration waits for that registration. The blocking
thread holds the platform watcher until it returns, so the task waits for that
thread and then drops the watcher. The walk reads the cancellation before each
directory, so the wait ends after the directory read that runs at that moment
(D-023).

A handover process is the exception of step 3. It hands its input to a process
that stays alive, as a clipboard write does. So a shutdown does not cancel it,
and its own deadline bounds it. [`clipboard.md`](clipboard.md) owns that rule.

Dropping a process future kills its child process. Dropping the runtime remains
a best-effort safety net. Normal editor shutdown must use the explicit consuming
shutdown operation.

Embedded shutdown consumes one `WorktreeEditor`. It rejects new work, cancels
the work that commits nothing, and closes its optional services. It never
cancels an accepted write (D-023). `shutdown(deadline)` waits
only until the supplied deadline. It does not abort a task that can have
committed a side effect. If the deadline expires first, it returns a bounded,
must-use `WorktreeDrain`. The drain owns the private executor, remaining tasks,
event reservations, and mandatory delivery until `WorktreeDrain::complete`
returns. `close()` waits for the writes without a deadline, and the host ends
that wait when it drops the future.

Terminal restoration also runs while the process unwinds from a panic. See
[`architecture.md`](architecture.md) for the release profile that keeps
unwinding available.

### Termination Signals

The default action of `SIGTERM`, `SIGINT`, and `SIGHUP` ends the process. The
editor then still holds raw mode, the alternate screen, and the enhanced
keyboard flags. No restore step runs, so a terminated editor would leave the
terminal unusable.

The terminal crate owns a termination source. It reports each of those three
signals as one value. The event loop reads that value beside its terminal
events, its worker results, and its language events, in every wait it performs.
The loop must observe a termination in each of its waits, including the wait
that holds a deadline.

A termination request ends the event loop through the same outcome as the last
closed window. The shutdown order above then runs, and terminal restoration runs
after it. The signal path adds no second exit path and no second restore step
list.

The standalone binary keeps one source for its whole run, so no signal is lost
between the event loop and the shutdown. The first signal ends the event loop.
A further `SIGINT` or `SIGTERM` ends the wait for the writes, and `SIGHUP` does
not. The queue of the source holds one request, and a further signal waits until
the binary takes it.

Only Unix defines these signals. macOS and Linux are the supported platforms. On
another platform the source reports no request, and the remaining exit paths
stay unchanged.

### Job Control

`Ctrl-Z` suspends kvim in Normal mode, in the Visual modes, and in the file
tree, as in Neovim. In Insert mode, in a prompt, and in a picker the key does
nothing. The terminal is in raw mode, so the key arrives as input. The event
loop then sends `SIGTSTP` to its process group, which is what the terminal does
outside raw mode. A parent in that group, for example `git commit`, stops too.

The terminal crate owns a job-control source that reports `SIGTSTP` and
`SIGCONT`. The event loop reads it in every wait. The request of the key and a
`SIGTSTP` of another process take this one path. The loop restores the terminal
through the ordinary restore steps. It stops the process with `SIGSTOP`. It
applies the setup steps again when the process continues. It then reads the
terminal size and draws a complete frame, because the shell owned the screen.
Background work is stopped with the process and continues with it. No write is
cancelled.

A `SIGCONT` without that stop, after a `SIGSTOP` of another process, also draws
a complete frame.

A stopped process runs again only when another process continues it. A kvim that
leads its session has no shell above it. A terminal emulator or a multiplexer
started it directly. kvim does not stop there, because nothing could continue
it.

### Skipped Terminal Events

A terminal event without a normalized form is skipped: a key release, a focus
report, a Shift-modified pointer report, and an empty paste. A skipped event is
no failure, and their number has no limit. The read yields to the event loop
after each one. So a terminal that sends them without a pause cannot keep the
loop from a termination signal or a completed request. Only a failed read of the
terminal counts toward the end of the editor.

### An Inherited Ignored `SIGCHLD`

A program can start kvim while it ignores `SIGCHLD`. A process inherits that
state. The system then drops the exit status of each child. So each wait ends
with "No child processes". No formatter, Git read, clipboard program, or
language server works.

The standalone program installs the `SIGCHLD` handler of its asynchronous
runtime before it starts the first child. A handler ends the ignored state, and
it stays for the life of the process.

An embedded editor never changes the signals of its host. The host must not
ignore `SIGCHLD` while kvim runs child processes. [`embedding.md`](embedding.md)
names this condition.

### Child Processes

A command of the process service reports its exit status also when it ended
before it read its complete input. The closed pipe is no failure of its own,
because the status and the error text of the command name the cause.

The end of a command ends the read of its output. The runtime then takes the
bytes that the pipes still hold and reads no further, as Neovim does. A process
that the command left behind can hold the pipes open, and it never holds the
result.
