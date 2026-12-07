# Marionette design

How and why Marionette is shaped the way it is. `PHILOSOPHY.md` is the law, `INTERFACE.md` is
the frozen contract, `OPERATION.md` is how to run it and what was measured. This file is the
mechanism and the reasoning between them.

<the-opening-problem>

## The opening problem

*"If I was going to perform laparoscopic surgery on a repo inside a container, how would I do
it?"*

Laparoscopy replaces one large opening with a few small sealed ports. The surgeon never touches
the organ. Everything done to the patient goes through an instrument passed through a port, and
everything known about the patient comes through one camera. Six properties make it work, and
each one forces a piece of this design.

| Laparoscopy | Why it matters | Marionette |
|---|---|---|
| The patient stays closed | The operator's hands are a contamination and damage risk | The target lives in a volume at `/target`. The caller has no path to it except tool calls. |
| A few small ports | Every opening is a wound and an infection route | One transport, stdio, opened by starting a process in the container. No listening socket exists. |
| Purpose-built instruments | A grasper cannot cut; the wrong action is not available | Nine single-verb tools from one registry. `edit` replaces an exact string; `write` replaces a file atomically. |
| The camera is the only truth | The surgeon acts on what the screen shows, so the screen must not lie | Read tools return bounded, exact views with their own truncation stated. A failure is an error, never text shaped like a result. |
| Instrument count | Nothing may be left inside the patient | A tool call leaves no process behind: the process group dies with the call, and init kills anything that escapes. |
| The sterile field | What can be done is decided before the first cut | The container's privileges are set at launch. `inspect` reports them; a denied operation says so. |

Two more follow from doing it remotely. The anesthesia monitor is Jitter: vitals of the host,
watched continuously, read on demand. And the surgeon's judgment stays outside the room: the
caller decides, the container executes, and no model runs inside it (`PHILOSOPHY.md` law 1).

The rest of this document is those eight rows as mechanism.

</the-opening-problem>

<topology>

## Process topology

One static binary, `marionette`, with four subcommands. One container runs one init and any
number of sessions.

```mermaid
flowchart LR
    C[caller: MCP client] -- "docker exec -i (stdio)" --> S1[marionette mcp]
    C2[second caller] -- "ssh device docker exec -i" --> S2[marionette mcp]
    I[marionette init, PID 1] -- "ready file" --> S1
    I -- "ready file" --> S2
    I -- supervises --> J[jitter]
    J -- "line protocol" --> I
    I -- "vitals file" --> S1
    S1 -- "run: child process groups" --> T[(/target)]
    S2 --> T
```

| Process | Lifetime | Owns |
|---|---|---|
| `marionette init` | The container's | Config validation, target acquisition, the ready file, Jitter, the vitals file, reaping, the orphan sweep |
| `marionette mcp` | One MCP session | One stdio JSON-RPC conversation and the children its `run` calls start |
| `marionette health` | One check | Nothing; reads facts and exits 0 or 1 |
| `jitter` | Init's, when configured | Telemetry sampling |

Sessions share no memory with init or with each other. What they share is the filesystem: the
target, the ready file, and the vitals file. A session that hits a broken invariant aborts
alone, and the next `docker exec` starts clean (PHILOSOPHY law 4).

### Source layout

| Module | Role |
|---|---|
| `src/main.rs` | Subcommand dispatch and process exit codes |
| `src/config.rs` | The six environment keys, their validation, and the ready file's format (one serializer, one parser) |
| `src/target.rs` | Mount check, owner check, clone acquisition, and the path resolver every file tool uses |
| `src/init.rs` | The init loop: acquire, publish, supervise Jitter, reap, sweep, stop |
| `src/session.rs` | The MCP session: line framing, lifecycle state machine, ordered execution, cancellation |
| `src/registry.rs` | The tool table: parameter specs, schema derivation, argument validation, dispatch |
| `src/tools/` | One file per tool family: `inspect.rs`, `view.rs` (`list`, `read`, `find`, `search`), `change.rs` (`write`, `edit`), `run.rs`, `vitals.rs` |
| `src/proc.rs` | Child process groups: spawn, bounded capture, deadline, kill |
| `src/glob.rs` | The glob matcher `find` and `search` use |
| `src/log.rs` | The one event writer (logfmt lines on stderr) |
| `src/sys.rs` | Every `unsafe` block: one libc call each |
| `src/health.rs` | The health check |

</topology>

<transport>

## Transport: stdio, and why there is no port

A transport has to answer two questions: who may call, and who can reach it. A listener answers
them with machinery of its own: a credential to issue and rotate, a bind address to get right,
and TLS or a tunnel the moment the caller is on another machine. The typical failure of a tool
server is exactly this machinery done wrong: an unauthenticated listener on every interface.

stdio removes the questions instead of answering them. A session is a process started inside
the container; its stdin and stdout are the wire.

- **Who may call:** whoever may start a process in the container. Locally that is access to the
  Docker socket. Remotely it is an SSH login that may run `docker exec`.
- **Who can reach it:** nobody over the network. The image exposes no port and the binary
  contains no listener, so there is nothing to bind wrongly.
- **Remote use:** `ssh <device> docker exec -i <container> marionette mcp`. SSH supplies the
  authentication, the encryption, and the revocation story (delete the key) that the operator
  already relies on for everything else.

The costs are real and stated. A session start costs one `docker exec` (measured in
`OPERATION.md`). A caller that cannot start a process, such as a hosted client, cannot connect;
that case is in `BACKLOG.md` with its trigger. The dispatcher takes lines and returns lines, so
adding a listener later touches one new module.

The wire is MCP: JSON-RPC 2.0, one message per line. Marionette implements the subset a tool
server needs: `initialize`, `ping`, `tools/list`, `tools/call`, and the `initialized` and
`cancelled` notifications. `INTERFACE.md` freezes it.

</transport>

<session>

## The session

```mermaid
stateDiagram-v2
    [*] --> Gate: marionette mcp starts
    Gate --> [*]: no live init (exit 69)
    Gate --> New: ready file valid, init alive
    New --> Ready: initialize
    New --> New: ping, unknown method (answered -32601)
    New --> [*]: a tool request, or a fault (exit 65)
    Ready --> Ready: ping, tools/list, tools/call
    Ready --> [*]: protocol fault (one error response, exit 65)
    Ready --> [*]: stdin EOF (in-flight child killed, exit 0)
```

**The gate.** A session reads `/run/marionette/ready`, which init wrote after it validated the
config and acquired the target. The file names init's pid and its start time in clock ticks.
The session reads `/proc/<pid>/stat` and requires the same start time. Readiness is therefore
computed from facts: a ready file left by an earlier boot names a start time no live process
has, and fails. The session takes its whole configuration from that file, never from its own
environment, so it cannot run with limits init did not validate.

**Two threads.** A reader thread turns stdin into messages. An executor thread runs requests
one at a time, in arrival order, and writes responses. Ordered execution is the contract: two
`edit` calls from one session never interleave. The reader stays free so it can act while a
`run` is in flight:

- `notifications/cancelled` for the in-flight request kills that call's process group. The
  call is dropped without a response, as MCP specifies. A cancelled request still queued is
  dropped the same way.
- EOF on stdin means the caller is gone. An in-flight `run` has its child group killed; any
  other tool finishes the step it is in, so a file replacement is never left half done; then
  the process exits without answering. Nothing keeps working for a caller that left.

**Faults.** A line that is not JSON, is not a request object, exceeds the line cap, or arrives
out of lifecycle order gets one JSON-RPC error and ends the session with exit 65. The caller is
broken and a broken caller is not accommodated. A well-formed request for something that does
not exist (an unknown method, an unknown tool, a bad argument) is the caller's mistake inside a
working conversation: it gets a JSON-RPC error and the session continues.

</session>

<registry>

## One tool vocabulary, defined once

`src/registry.rs` holds one table. Each entry is a name, a description, a parameter list, and a
handler. A parameter is a name, a kind (`Str`, `Int` with bounds, `Bool`, `StrList`), whether it
is required, and a description.

Everything else is derived from the table:

- `tools/list` renders each entry's JSON Schema from its parameter list
  (`additionalProperties: false`, the bounds, the required set).
- `tools/call` validates arguments against the same list before the handler runs. A missing
  required argument, a wrong type, an out-of-range integer, or an unknown key is a JSON-RPC
  `-32602` error naming the parameter.
- The handler receives validated arguments through typed getters. A getter asked for a name the
  table does not declare panics, which is abort: a programming error ends the session instead
  of reaching the caller as tool output.

There is no second list to drift from the first. Bounds that come from config
(`run_timeout_max_s`) are read into the schema at session start, so the schema the caller sees
states the limit that will be enforced.

The nine tools and why each exists:

| Tool | Verb | Reason it is its own tool |
|---|---|---|
| `inspect` | Report the field | One call tells a caller where it is: target, git state, user, capabilities, programs, limits |
| `list` | Show a directory | Typed, sized entries; the camera's wide shot |
| `read` | Show a file | Line-ranged, capped, with the continuation stated |
| `find` | Locate files by name | Glob over the tree, regular files only |
| `search` | Locate lines by content | Regex over file contents, with what was skipped counted |
| `write` | Replace a file | Atomic: the old content or the new, never a partial |
| `edit` | Replace a string | The scalpel: exact match, exactly once unless told otherwise |
| `run` | Execute a program | Everything else, bounded and counted |
| `vitals` | Read the monitor | Jitter's latest window, or a loud absence |

`run` takes an argument vector, not a command string. There is no implicit shell, so there is no
quoting layer to get wrong and no promise about which shell it is. Where the image has a shell,
a pipeline is `["sh", "-c", "..."]`, chosen by the caller. Git is a program `run` executes; a
separate git tool would add a name without adding a capability.

</registry>

<target>

## The target

The target is always `/target`. How it got there is `MARIONETTE_TARGET`:

- `attach`: the operator mounted something at `/target` (a bind mount of a device's code or
  logs, or an existing volume). Init uses it as it is.
- `clone:<source>`: `/target` is an empty volume and init runs `git clone -- <source> /target`
  under `MARIONETTE_CLONE_TIMEOUT_S`.

Init checks three facts before it publishes readiness:

1. **`/target` is a mount point**, read from `/proc/self/mountinfo`. Without a mount, writes
   would land in the container layer and vanish with it. This is refused at startup.
2. **Attached targets are owned by the container's user.** A mismatch is what makes git refuse
   a repository ("dubious ownership") and what leaves root-owned files in a host tree. Init
   names both uids and exits; the fix is the launcher's `--user`.
3. **A clone is complete or absent.** After `git clone` succeeds, init records the source in
   the clone's own git config (`marionette.cloneSource`). On a later start, a non-empty
   `/target` is reused only if that key equals the configured source. Anything else, including
   a clone that was killed halfway, is refused with the instruction to remove the volume. Init
   never deletes target data.

A restart does not fetch or reset. The target is the one durable thing in the system and a
restart is not a sync.

### Path resolution

Every file tool resolves its `path` through one function, `target::resolve`:

1. A relative path is joined onto `/target`; an absolute path is taken as given.
2. The longest existing prefix is canonicalized by the kernel, which resolves symlinks and
   `..` the way every program does (`link/..` is the parent of the link's target, not of the
   link). The remainder, which does not exist yet, is appended; a `..` in it is `not_found`,
   because there is nothing to be the parent of.
3. A prefix that ends at a dangling symlink is `io_error`: where it points cannot be checked.
4. The result must be `/target` or lie under `/target/`. Otherwise the error is
   `outside_target`.

This guards file tools against path mistakes and escaping symlinks. It is not a security
boundary and no document says it is: `run` executes arbitrary programs, so the boundary is the
container and what was mounted into it. The walker behind `find` and `search` never follows a
symlink; it counts the ones it skipped and reports the count.

</target>

<changes>

## Changing files

`write` and `edit` share one commit path (`tools/change.rs::replace_file`):

1. Write the new content to a temporary file in the same directory, created exclusively: a
   file that already has that name is someone else's, and the call fails without touching it.
2. `fsync` it.
3. Give it the mode of the file it replaces, or `0644` for a new file.
4. `rename` it over the destination.
5. `fsync` the directory.

A kill or a full disk at any step leaves the old file intact or the new file complete. The
reported byte count is the length of the bytes written. Text is UTF-8 by statement in the code,
not by the image's locale; a file that is not valid UTF-8 is `not_utf8`, never a silent
mis-decode.

`edit` reads the file, requires `old` to occur exactly once (or at least once with
`replace_all: true`), and commits the result through the same path. Zero matches is `no_match`;
several without `replace_all` is `ambiguous_match` with the count. The caller learns its view of
the file was wrong instead of getting a wrong edit.

</changes>

<run>

## Running programs

```mermaid
stateDiagram-v2
    [*] --> Spawned: fork, setsid, exec
    [*] --> Failed: exec fails (program_not_found, permission_denied)
    Spawned --> Exited: child exits
    Spawned --> Killed: deadline passes (timed_out)
    Spawned --> Killed: cancelled, or stdin EOF
    Exited --> Swept: kill the process group, drain pipes
    Killed --> Swept: kill the process group, drain pipes
    Swept --> [*]: result
```

`src/proc.rs` is the only place a child is started.

- **Own group.** The child calls `setsid` before `exec`, so it leads a new session and process
  group. Its stdin is `/dev/null`. It also sets a parent-death signal, so a session that aborts
  takes its direct child with it.
- **Closed environment.** The child's environment is built from nothing: `PATH` (init's),
  `HOME`, `LANG`, `TERM`, the three git prompt and pager keys, and the git author and committer
  variables when `MARIONETTE_GIT_IDENTITY` is set. Nothing else from the container's
  environment reaches a child.
- **A deadline on every call.** `timeout_s` is a required argument, capped by
  `MARIONETTE_RUN_TIMEOUT_MAX_S`. There is no default timeout to repeat in seven places.
- **Bounded capture.** stdout and stderr are drained completely, so a chatty child never blocks
  on a full pipe, but only `MARIONETTE_OUTPUT_MAX_BYTES` of each is kept: the head and the tail,
  with the dropped byte count between them. The total is always reported.
- **The sweep.** When the direct child exits, or the deadline passes, or the call is cancelled,
  `kill(-pgid, SIGKILL)` takes the whole group. A background child holding the pipes cannot
  stall the call, and cannot outlive it.

A process can still leave its group by calling `setsid` itself. It then reparents to PID 1,
which is init. Every tick, init lists processes whose parent is PID 1, and kills any it did not
start. This runs only when init really is PID 1. With `--pid host`, PID 1 is the host's init
and its children are the host's daemons, so the sweep is off and `inspect` reports
`orphan_sweep: off`. That guard is the difference between cleaning up and killing a device.

**What counts as failure.** The tool's job is to run the program and report what happened. A
program that exits non-zero was run and reported: that is a result (`isError: false`) with the
exit code in the header, because `grep` finding nothing is not a fault. A program that could
not be started, was killed by the deadline, or died from a signal is an error, and the error
still carries whatever output was captured.

</run>

<vitals>

## Jitter and the vitals

Both images carry a static `jitter` binary built from Jitter's source in a build stage. When
`MARIONETTE_JITTER` names a config file, init starts Jitter with it. The config's sink must be
stdout.

Init reads Jitter's line protocol from the pipe. Every record of one window carries the same
timestamp, so a new timestamp means the previous window is complete; init then writes that
window to `/run/marionette/vitals` by temporary file and rename. The `vitals` tool reads the
file and compares the window's time to the clock: more than `VITALS_STALE_S` away in either
direction is `vitals_stale`. A monitor that stopped updating is reported as stopped, not shown
as the last good reading.

The tool returns the window twice, for two readers. The text body is a tab-separated table,
one row per stream, with floats rounded to four significant digits: tabular text costs a
model about half the tokens of the same data as JSON. The result's `structuredContent`
carries the same rows as a JSON document with exact values, for a caller that parses.

If Jitter exits, init logs it and exits 70. The same holds if the relay stops while Jitter
still runs: a read error, a line that is not a record, a window that cannot be published, or
Jitter closing its stdout. Jitter treats a missing kernel source as fatal by
design, and a configured monitor that died is not a state to keep operating in. The restart
policy brings the container back clean, or shows the operator a crash loop with a named cause.

What Jitter sees depends on how the container was launched: with the host's network namespace
it reports the host's interfaces, without it the container's. Jitter's own `check` subcommand
validates a config against the kernel it will run on; `OPERATION.md` has the recipe.

</vitals>

<observability>

## What it emits

One writer, `log::event`, produces one logfmt line per event on stderr: a timestamp, a level, an
event slug, and key-value fields. Init's lines go to the container log. A session's lines go to
the stderr of its `docker exec`, which the MCP client captures.

Each tool call is one wide event: the tool, the request id, whether it succeeded, the error
slug, the duration, and the result size. Arguments and file contents are never logged.

Health is a question, not a port: `marionette health` exits 0 only if the ready file is valid,
the init it names is alive, `/target` is still a mount, and (when Jitter is on) the vitals are
fresh. The image's `HEALTHCHECK` runs it.

</observability>

<out-of-scope>

## Out of scope

- No model runs inside the container. Local agents with their own tools are deferred.
- No network listener, and so no TLS, tokens, or sessions over HTTP.
- No durable state of Marionette's own. The target is the operator's data; everything under
  `/run/marionette` is rebuilt at every start.
- No sandbox inside the container. The container is the sandbox.

Details and triggers are in `BACKLOG.md`.

</out-of-scope>
