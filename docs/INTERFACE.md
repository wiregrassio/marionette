# Marionette interface

The frozen contract: the process boundary, configuration, the ready and vitals files, the MCP
wire, every tool, every error, and the event log. A change here is a breaking change. Mechanism
and rationale are in `DESIGN.md`; measured numbers are in `OPERATION.md`.

Each section names what enforces it.

<process-boundary>

## Process boundary

| Property | Contract | Enforced by |
|---|---|---|
| Binary | `/bin/marionette`, statically linked, Linux only | `Dockerfile`; `src/main.rs` compile guard |
| Entry | `ENTRYPOINT ["/bin/marionette"]`, `CMD ["init"]` | `Dockerfile` |
| Target root | `/target` | `target::ROOT` |
| Run directory | `/run/marionette`, writable by the container user | `config::RUN_DIR`; the launcher mounts a tmpfs there |
| Listening sockets | None | No listener exists in the source |
| Images | `core`: scratch plus `/bin/marionette` and `/bin/jitter`. `kit`: alpine plus the same two binaries, `git`, `iperf3`, `jq` | `Dockerfile` |

### Subcommands

`marionette <subcommand>` takes exactly one argument. Anything else exits 64.

| Subcommand | Does | Exits |
|---|---|---|
| `init` | Validates config, acquires the target, publishes the ready file, supervises Jitter, reaps, sweeps orphans. Runs until signalled. | 0 on SIGTERM or SIGINT; 78; 69; 70 |
| `mcp` | Serves one MCP session on stdin and stdout. | 0 on stdin EOF; 65; 69 |
| `health` | Prints `ok` and exits 0, or prints `unhealthy: <slug>: <detail>` and exits 1. | 0; 1 |
| `version` | Prints `marionette <version>`. | 0 |

### Exit codes

| Code | Meaning | Who |
|---|---|---|
| 0 | Clean stop | all |
| 1 | Unhealthy | `health` |
| 64 | Bad command line | all |
| 65 | The MCP client broke the protocol | `mcp` |
| 69 | Not available: the target could not be acquired, or no live init | `init`, `mcp` |
| 70 | Init lost something it supervises or needs: Jitter exited, the vitals relay failed, the orphan sweep could not read `/proc`, or signal handlers could not be installed | `init` |
| 78 | Invalid configuration | `init` |
| 134 (SIGABRT) | A broken internal invariant. `panic = "abort"`. | all |

Before exit 65, 69, 70, or 78 the process writes one `level=error` event naming the cause.
Exit 64 writes a usage line to stderr. `health` writes its reason to stdout.

</process-boundary>

<configuration>

## Configuration

Six environment variables, read once by `init`. Every key is required. A key that is unset,
empty, or begins with `SENTINEL_` fails startup with exit 78 and an event naming the key.
There are no defaults. Enforced by `config::Config::from_lookup`.

| Key | Grammar | Meaning |
|---|---|---|
| `MARIONETTE_TARGET` | `attach` or `clone:<source>` | How `/target` is acquired. `<source>` is non-empty and is passed to `git clone` after `--`. |
| `MARIONETTE_GIT_IDENTITY` | `none` or `Name <email>` | The author and committer `run` children see. `none` sets no identity. |
| `MARIONETTE_RUN_TIMEOUT_MAX_S` | integer, 1 to 86400 | Ceiling for the `run` tool's `timeout_s`. |
| `MARIONETTE_OUTPUT_MAX_BYTES` | integer, 1024 to 8388608 | Cap on the body of any one tool result block. |
| `MARIONETTE_CLONE_TIMEOUT_S` | integer, 1 to 86400 | Deadline for `git clone` in `clone:` mode. Required in `attach` mode too. |
| `MARIONETTE_JITTER` | `off` or an absolute path | The Jitter config init runs. The file must exist. |

`init` also records its own `PATH`; it is the `PATH` every `run` child gets. An unset `PATH` is
exit 78.

</configuration>

<startup>

## Startup

`init` performs these steps in order and stops at the first failure.

| Step | Check or action | Failure |
|---|---|---|
| 1 | Rebuild the run directory: remove the ready file, the vitals file, their temporary files, and the whole `home` directory left by an earlier run. | exit 69 `run_dir_unwritable` |
| 2 | Parse and validate the six keys and `PATH`. | exit 78 `config_invalid` |
| 3 | `/target` is a mount point in `/proc/self/mountinfo`. | exit 69 `target_not_mounted` |
| 4 | `attach`: the owner uid of `/target` equals the process's effective uid. | exit 69 `target_owner_mismatch` |
| 5 | `clone:`: if `/target` has no entries at all, run `git clone -- <source> /target`, then `git -C /target config marionette.cloneSource <source>`. If it is not empty, `git -C /target config --get marionette.cloneSource` must print exactly `<source>`. | exit 69 `clone_failed`, `clone_timeout`, `target_not_empty`, `program_not_found` |
| 6 | Create `/run/marionette/home` (mode 0700) and install the stop-signal handlers. | exit 69 `run_dir_unwritable`; exit 70 `signal_setup_failed` |
| 7 | If Jitter is configured, start it: `jitter run <path>`. | exit 70 `jitter_spawn_failed` |
| 8 | Write the ready file atomically. Emit `event=ready`. | exit 69 `run_dir_unwritable` |

After step 8 init loops every `init::TICK_MS` (200 ms): reap exited children, sweep orphans,
check Jitter. On SIGTERM or SIGINT it kills Jitter's process group, removes the ready file, and
exits 0.

**Orphan sweep.** Only when init's pid is 1: every process whose parent pid is 1 and which init
did not start is sent SIGKILL, with one `event=orphan_killed` per process. When init's pid is
not 1 the sweep never runs. Enforced by `init::sweep_orphans`.

**Jitter death.** If Jitter exits for any reason while init is running, init emits
`event=jitter_exited` with the status and exits 70. If the thread relaying Jitter's records
stops while Jitter is still running (a read error, a line that is not
`<record> <integer timestamp>`, a window that cannot be published, or Jitter closing its
stdout), init emits
`event=vitals_relay_failed` and exits 70. If the sweep cannot list `/proc`, init emits
`event=orphan_sweep_failed` and exits 70.

</startup>

<ready-file>

## The ready file

`/run/marionette/ready`, written by init with a temporary file and a rename. UTF-8, one
`key=value` per line, exactly these keys in this order. One serializer and one parser:
`config::Ready::render`, `config::Ready::parse`. A missing key, an unknown key, a repeated key,
or a value that fails the key's grammar is a parse failure.

| Key | Value |
|---|---|
| `version` | The marionette version that wrote the file |
| `init_pid` | Init's pid |
| `init_start_ticks` | Field 22 of `/proc/<init_pid>/stat` when init started |
| `target` | `MARIONETTE_TARGET` as validated |
| `git_identity` | `MARIONETTE_GIT_IDENTITY` as validated |
| `run_timeout_max_s` | integer |
| `output_max_bytes` | integer |
| `clone_timeout_s` | integer |
| `jitter` | `off` or the path |
| `path` | Init's `PATH` |

A session or a health check accepts the file only if `version` equals its own version, the
start time of the process `init_pid` equals `init_start_ticks`, and that process is not a
zombie. Enforced by
`config::Ready::load_live`.

</ready-file>

<wire>

## MCP wire

JSON-RPC 2.0 over stdio. Each message is one line of UTF-8 JSON terminated by `\n`. The server
writes only JSON-RPC messages to stdout; events go to stderr. Enforced by `src/session.rs`.

| Property | Contract |
|---|---|
| Protocol versions | `2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05` (`session::PROTOCOL_VERSIONS`). `initialize` answers with the client's version if it is one of these, otherwise with `2025-11-25`. |
| Server info | `{"name": "marionette", "version": "<version>"}` |
| Capabilities | `{"tools": {}}` |
| Instructions | A short orientation string in the `initialize` result (`session::INSTRUCTIONS`). |
| Request line cap | 8388608 bytes (`session::MAX_LINE_BYTES`) |
| Ordering | Requests execute one at a time in arrival order; responses are written in that order. |
| Server-initiated requests | None. |

### Methods

| Method | When | Result |
|---|---|---|
| `initialize` | First request, once | `protocolVersion`, `capabilities`, `serverInfo`, `instructions` |
| `ping` | Any time | `{}` |
| `tools/list` | After `initialize` | `{"tools": [...]}`, every registry entry in registry order |
| `tools/call` | After `initialize` | A tool result (below) |

Notifications: `notifications/initialized` is accepted and ignored.
`notifications/cancelled` with `params.requestId` cancels that request: if it is executing a
`run`, the child group is killed and no response is sent; if it is queued, it is dropped with
no response; otherwise the notification is ignored. Any other notification is ignored.

### Faults that end the session

Each produces one error response (with `id: null` when the id cannot be known), one
`event=protocol_fault`, and exit 65. Requests read before the faulty line are answered first,
in order. A line that is not JSON (an empty or whitespace-only line included) or is over the
cap also kills an executing `run` at once: after such a line nothing more is read, so the
call could no longer be cancelled.

| Fault | Code |
|---|---|
| A line that is not valid JSON | `-32700` |
| A line longer than the cap | `-32600` |
| Valid JSON that is not an object with `"jsonrpc": "2.0"` and a string `method` (arrays and responses included) | `-32600` |
| A request `id` that is neither a string nor an integer | `-32600` |
| `tools/list` or `tools/call` before `initialize` | `-32600` |
| A second `initialize` | `-32600` |

### Errors that do not end the session

| Condition | Code |
|---|---|
| Unknown method, before or after `initialize` (clients probe for methods a server may not have, such as `server/discover`) | `-32601` |
| `tools/call` naming an unknown tool | `-32602` |
| `tools/call` whose `arguments` fail the tool's parameter table: missing required, wrong type, integer out of range, empty string where one is required, unknown key | `-32602`, message names the parameter |

### End of input

EOF on stdin means the caller hung up. An executing `run` has its child group killed. Any
other executing tool finishes its work, so a file replacement is never abandoned halfway.
No response is written for the executing request or for any queued one, and the process exits
0 after `event=session_end reason=eof`. A session lives exactly as long as its stdin is open. A client
that pipes requests in and closes stdin at once will see no responses; hold stdin open until
the last response arrives.

</wire>

<tool-results>

## Tool results

Every `tools/call` result is `{"content": [...], "isError": <bool>}`. Every content item is
`{"type": "text", "text": ...}`.

- **Success:** `content[0]` is the header: `key: value` lines, the keys and order fixed per
  tool below. Later blocks are bodies, also fixed per tool. A body block is present even when
  empty.
- **Error:** `isError` is true and `content[0]` is exactly `error: <slug>: <detail>`. The slug
  is from the closed list under Errors. `run` errors that captured output carry the same header
  and body blocks after the error line's block.
- **`structuredContent`** is present only where a tool's contract defines it (`vitals`).
- **Truncation is always stated.** A body never exceeds `output_max_bytes`. When a tool cuts
  output, a header key says so and says how to get the rest.

Paths in headers and bodies are relative to `/target`, with `.` for the root. An error detail
is for a human and may name the absolute path.

**Names are escaped** wherever a file name or path appears in a header or body
(`target::escape`), so one entry is always one line and distinct names stay distinct:
`\` becomes `\\`, newline `\n`, carriage return `\r`, tab `\t`, any other control
character `\xNN` (two lowercase hex digits; a control character above U+007F is written
as one `\xNN` per byte of its UTF-8 encoding), and each byte that is not valid UTF-8 `\xNN`.

</tool-results>

<tools>

## Tools

Nine tools, in this order in `tools/list`. Names, parameters, and header keys are frozen.
`path` parameters resolve through `target::resolve`: relative to `/target`, or absolute under
it.

### inspect

No parameters. Header only.

| Header key | Value |
|---|---|
| `marionette` | version |
| `target` | `/target` |
| `target_mode` | `attach` or `clone:<source>` |
| `target_writable` | `true` or `false` (an `access(W_OK)` probe of `/target`) |
| `git` | `<branch> <short-head> clean`; or `<branch> <short-head> dirty(<n>)` where `<n>` counts changed or untracked paths (`dirty(many)` when the status exceeds 1 MiB); or `none` when `/target` is not a work tree; or `unavailable` when `git` is not on `PATH`; or `error(<git's first stderr line>)` when git refuses for another reason |
| `user` | `uid=<n> gid=<n>` |
| `init_pid1` | `true` or `false` |
| `orphan_sweep` | `on` or `off` |
| `capabilities` | Comma-separated effective capability names in bit order (`cap_chown`, ...), or `none` |
| `network_interfaces` | Comma-separated names from `/proc/net/dev` |
| `programs` | Comma-separated members of the probe list that this user can execute from `PATH` (the kernel's access check), or `none` |
| `programs_missing` | The members not found, or `none` |
| `jitter` | `on` or `off` |
| `run_timeout_max_s` | integer |
| `output_max_bytes` | integer |

The probe list is `sh`, `git`, `jq`, `iperf3`, `ip`, `ss`, `ping`, `curl`, `tcpdump`,
`journalctl` (`tools/inspect.rs::PROBE_PROGRAMS`). A detached HEAD reports the branch as
`(detached)`. A repository with no commits reports the head as `(none)`.

### list

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `path` | string | yes | Directory to list |

Header: `path`, `entries` (total in the directory), `shown`, `truncated`.
Body: one entry per line, sorted by name bytewise: `<kind> <size> <name>`. Kind is `d`
directory, `f` regular file, `l` symlink, `o` other. Size is the byte size for `f`, `-`
otherwise. Entries are not followed. Truncation keeps whole lines from the start.

Errors: `not_found`, `not_a_directory`, `outside_target`, `io_error`.

### read

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `path` | string | yes | File to read |
| `start_line` | integer, 1 or more | no | First line to return. Absent means 1. |
| `max_lines` | integer, 1 or more | no | Most lines to return. Absent means no line limit. |

Header: `path`, `bytes` (file size), `lines` (`<first>-<last> of <total>`, or `0-0 of 0` for an
empty file), `truncated`, and `next_start_line` only when truncated.
Body: the selected lines exactly as stored, line endings included.

Lines are split on `\n`. The body stops before the first line that would pass `max_lines` or
`output_max_bytes`; `truncated` is true whenever the last line returned is not the file's last
line. A `start_line` past the end of a non-empty file is `out_of_range`.

Errors: `not_found`, `not_a_file`, `not_utf8`, `too_large` (file over 67108864 bytes,
`tools/view.rs::MAX_FILE_BYTES`), `line_too_long` (the first selected line alone exceeds
`output_max_bytes`), `out_of_range`, `outside_target`, `io_error`.

### find

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `path` | string | yes | Directory to search under |
| `glob` | string | yes | Pattern matched against each file's path relative to `path` |

Glob grammar (`src/glob.rs`): `?` matches one character other than `/`; `*` matches any run of
characters other than `/`; `**` matches any run including `/`; `**/` also matches nothing, so
`**/x` matches `x` at any depth including the top; every other character matches itself. The
whole relative path must match.

Header: `matches`, `shown`, `truncated`, `skipped_symlinks`.
Body: matching regular files, one path per line relative to `/target`, sorted bytewise.

The walk never follows symlinks and never descends into a directory named `.git`. Symlinks met
are counted in `skipped_symlinks`, not matched.

Errors: `not_found`, `not_a_directory`, `too_large`, `outside_target`, `io_error`.

### search

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `path` | string | yes | File or directory to search |
| `pattern` | string | yes | Regular expression (`regex-lite` syntax), matched per line |
| `glob` | string | no | Restrict to files whose path relative to `path` matches. Ignored when `path` is a file. |

Header: `matches`, `shown`, `truncated`, `files_searched`, `skipped_binary`, `skipped_large`,
`skipped_symlinks`.
Body: one line per matching line, `<path>:<line>:<text>`, files in bytewise path order, lines
in file order. `<text>` is the line without its line ending, cut to 512 bytes
(`tools/view.rs::MAX_MATCH_BYTES`) on a character boundary with ` [cut]` appended when cut.

Same walk as `find`. A file that is not valid UTF-8 counts in `skipped_binary`; a file over
`MAX_FILE_BYTES` counts in `skipped_large`.

Errors: `invalid_pattern`, `not_found`, `too_large`, `outside_target`, `io_error`.

### write

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `path` | string | yes | File to create or replace |
| `content` | string, may be empty | yes | The whole new content |

Creates missing parent directories and syncs each directory it created into its parent.
Replaces atomically (temporary file in the same directory, created exclusively so an existing
file of that name is never touched, `fsync`, `rename`, `fsync` of the directory). A replaced file keeps its permission bits; a new
file is `0644`.

Header: `path`, `bytes` (bytes written), `created` (`true` when the file did not exist).
No body.

Errors: `is_a_directory`, `outside_target`, `io_error` (the OS error text, for example a
read-only target or a full disk).

### edit

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `path` | string | yes | File to change |
| `old` | string, not empty | yes | Exact text to find |
| `new` | string, may be empty | yes | Replacement text |
| `replace_all` | boolean | yes | `false`: `old` must occur exactly once. `true`: every occurrence is replaced and at least one must exist. |

Commits through the same atomic path as `write`. Occurrences are counted at every position
where `old` begins, overlapping ones included, so `aa` occurs twice in `aaa` and is ambiguous.
With `replace_all` the replacements are made left to right without overlap, and `replacements`
is the number made.

Header: `path`, `replacements`, `bytes` (new file size). No body.

Errors: `no_match`, `ambiguous_match` (detail gives the count), `no_change` (`old` equals
`new`), `not_found`, `not_a_file`, `not_utf8`, `too_large`, `outside_target`, `io_error`.

### run

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `argv` | list of strings, at least one | yes | Program and arguments. `argv[0]` is looked up on `PATH` unless it contains `/`. |
| `cwd` | string | yes | Working directory, a directory under `/target` |
| `timeout_s` | integer, 1 to `run_timeout_max_s` | yes | Deadline in seconds |

No shell is implied. The child runs in its own session and process group with stdin from
`/dev/null` and exactly this environment:

| Variable | Value |
|---|---|
| `PATH` | The ready file's `path` |
| `HOME` | `/run/marionette/home` |
| `LANG` | `C.UTF-8` |
| `TERM` | `dumb` |
| `GIT_TERMINAL_PROMPT` | `0` |
| `GIT_PAGER`, `PAGER` | `cat` |
| `GIT_AUTHOR_NAME`, `GIT_COMMITTER_NAME` | The identity's name, only when an identity is configured |
| `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_EMAIL` | The identity's email, only when an identity is configured |

When the call ends for any reason the whole process group is sent SIGKILL.

Header: `exit_code` (integer, or `-` when there is none), `signal` (integer, or `-`),
`timed_out`, `duration_ms`, `stdout_bytes`, `stdout_truncated`, `stderr_bytes`,
`stderr_truncated`.
Bodies: block 1 is stdout, block 2 is stderr. Bytes that are not valid UTF-8 are replaced with
U+FFFD. A stream that does not fit in `output_max_bytes` keeps its head and its tail, each cut
on a character boundary, around the line `[... cut ...]` (`proc::CUT_MARKER`), and
`<stream>_truncated` is true. `<stream>_bytes` is always the true total the program wrote. A
stream still open one second after the group was killed (held by a process that left the
group) is returned as captured so far, with `<stream>_truncated` true.

| Outcome | `isError` | First block |
|---|---|---|
| The program exited, any code | `false` | the header |
| The deadline passed | `true` | `error: timed_out: ...`, then header, stdout, stderr |
| The program died from a signal | `true` | `error: killed_by_signal: ...`, then header, stdout, stderr |
| `argv[0]` not found | `true` | `error: program_not_found: ...` |
| `argv[0]` not executable | `true` | `error: permission_denied: ...` |
| Any other spawn failure | `true` | `error: spawn_failed: ...` |
| `cwd` invalid | `true` | `error: not_found`, `not_a_directory`, or `outside_target` |

### vitals

| Parameter | Kind | Required | Meaning |
|---|---|---|---|
| `prefix` | string | no | Return only records whose measurement name starts with this |

Header: `window` (the window's timestamp, RFC 3339 UTC, second precision), `age_s`, `records`
(after filtering), `shown`, `truncated`.

Body: a tab-separated table. The first line is the column names: `measurement`, `tags`, then
`count`, `min`, `p5`, `p50`, `p95`, `max`, `mean`, `value` (`tools/vitals.rs::COLUMNS`). Each
following line is one record of the latest complete window, in the order Jitter wrote them.
`tags` is the record's `key=value` pairs joined by commas, or `-`. A distribution record fills
`count` through `mean`; a point reading fills `value`; a column the record lacks is `-`. A field
outside these columns is appended as `name=value`. Integers are exact; floats are rounded to
four significant digits at any magnitude and printed without trailing zeros (`12345.6` is
`12350`, `2.5` is `2.5`). The column line counts toward `output_max_bytes` and not toward
`shown`.

The result also carries `structuredContent`, the same rows with exact values:

```json
{"window": "<as the header>", "age_s": 1, "truncated": false,
 "records": [{"measurement": "system.cpu.utilization_percent",
              "tags": {"service": "jitter", "host": "h", "cpu": "all"},
              "fields": {"count": 10, "min": 3.1, "p5": 3.1, "p50": 4.6, "p95": 9.2,
                         "max": 9.2, "mean": 5.0}}]}
```

`records` holds exactly the `shown` records. No other tool returns `structuredContent`.

Errors: `jitter_off`, `vitals_unavailable` (no window published yet, or any record in the
window that is not line protocol, whether or not `prefix` selects it), `vitals_stale` (the
latest window's timestamp is more than 5 seconds from the clock, in either direction, `tools/vitals.rs::VITALS_STALE_S`).

</tools>

<vitals-file>

## The vitals file

`/run/marionette/vitals`, written by init with a temporary file and a rename each time a Jitter
window completes. Line 1 is `window_ns=<unix nanoseconds>`. Each following line is one
line-protocol record with its trailing timestamp field removed. A window is complete when a
record with a different timestamp arrives. Enforced by `init::relay_vitals`.

</vitals-file>

<errors>

## Errors

The closed set of tool error slugs (`registry::Slug`). A slug never changes meaning.

| Slug | Meaning |
|---|---|
| `outside_target` | The path resolves outside `/target` |
| `not_found` | The path does not exist |
| `not_a_file` | The path exists and is not a regular file |
| `not_a_directory` | The path exists and is not a directory |
| `is_a_directory` | A file was required for writing and the path is a directory |
| `not_utf8` | The file is not valid UTF-8 |
| `too_large` | The file exceeds `MAX_FILE_BYTES` (also when it grows past the limit while being read), or a walk met more than 1000000 entries (`tools/view.rs::MAX_WALK_ENTRIES`) |
| `line_too_long` | One line exceeds `output_max_bytes` |
| `out_of_range` | `start_line` is past the end of the file |
| `invalid_pattern` | The regular expression does not compile |
| `no_match` | `edit`: `old` does not occur |
| `ambiguous_match` | `edit`: `old` occurs more than once and `replace_all` is false |
| `no_change` | `edit`: `old` equals `new` |
| `io_error` | The operating system refused; the detail is its message. Also: a path that passes through a dangling symbolic link, an entry that vanished while a directory was being read, and (`inspect`) an unreadable `/proc` file |
| `program_not_found` | `run`: `argv[0]` is not on `PATH` or does not exist |
| `permission_denied` | `run`: `argv[0]` is not executable by this user |
| `spawn_failed` | `run`: the process could not be started |
| `timed_out` | `run`: the deadline passed and the group was killed |
| `killed_by_signal` | `run`: the program died from a signal it did not get from the deadline |
| `jitter_off` | `vitals`: Jitter is not configured |
| `vitals_unavailable` | `vitals`: no window has been published |
| `vitals_stale` | `vitals`: the latest window is too old |

</errors>

<events>

## Events

One line per event on stderr: `ts=<RFC 3339 UTC, millisecond precision> level=<info|error>
event=<slug>` followed by `key=value` fields. A value containing a space, `=`, or `"` is
double-quoted with `\"` and `\\` escapes. One writer: `log::event`.

| Event | Emitted by | Fields |
|---|---|---|
| `config_invalid` | init | `key`, `reason` |
| `target_not_mounted`, `target_owner_mismatch`, `target_not_empty`, `clone_failed`, `clone_timeout`, `program_not_found`, `run_dir_unwritable` | init | `detail` |
| `clone_started`, `clone_done` | init | `source`, `duration_ms` on done |
| `jitter_started` | init | `pid` |
| `jitter_spawn_failed`, `jitter_exited`, `vitals_relay_failed`, `orphan_sweep_failed`, `signal_setup_failed` | init | `detail` |
| `ready` | init | `version`, `target`, `pid1`, `jitter` |
| `orphan_killed` | init | `pid`, `comm` |
| `stopping` | init | `signal` |
| `not_ready` | session, health | `detail` |
| `session_start` | session | `version` |
| `tool_call` | session | `tool`, `id`, `ok`, `slug` (`-` on success), `duration_ms`, `bytes` |
| `protocol_fault` | session | `code`, `detail` |
| `session_end` | session | `reason` (`eof` or `fault`), `calls` |

Tool arguments and file contents are never written to the log.

</events>

<health>

## Health

`marionette health` succeeds only when all of these hold, checked in order:

| Check | Slug on failure |
|---|---|
| The ready file loads and its init is alive (`Ready::load_live`) | `not_ready` |
| `/target` is a mount point | `target_not_mounted` |
| Jitter is `off`, or the vitals file's window is within 5 seconds of the clock | `vitals_stale` or `vitals_unavailable` |

</health>

<trust>

## Trust

| Subject | Trusted with | Checked | Enforced by |
|---|---|---|---|
| Whoever can start a process in the container | Everything the container can do | Nothing in-band; the gate is Docker or SSH access | The absence of a listener |
| The MCP caller's requests | Arbitrary program execution inside the container | Shape, lifecycle, and each tool's parameter table | `session.rs`, `registry.rs` |
| File-tool paths | Reads and writes under `/target` | Containment after symlink resolution. A guard against mistakes, not a security boundary: `run` is unrestricted. | `target::resolve` |
| Programs started by `run` | The container's privileges | Deadline, process group, closed environment | `proc.rs` |
| The Jitter config | Whatever Jitter does with it | Jitter's own validation | Jitter |
| The clone source | Being fetched by `git` | Passed after `--`, never through a shell | `target::acquire` |

What the container can touch is decided by the flags it was launched with (user, mounts,
network and pid namespaces, capabilities). Marionette adds no privilege and hides none:
`inspect` reports what it has.

</trust>
