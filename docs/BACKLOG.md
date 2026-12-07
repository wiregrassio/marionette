# Marionette backlog

Design limits, deferred work, known defects, and verification gaps. Design limits are permanent
choices; deferred items have a trigger for when they ship; defects are narrow bugs awaiting a
fix; a verification gap is a claim not yet proven by a test.

<design-limits>

## Design limits

### Platform

- **Linux only, kernel 5.3 or newer.** `/proc`, process groups, parent-death signals, and
  `pidfd_open` (5.3). A non-Linux build fails at a compile guard. An older kernel makes every
  `run` fail with `spawn_failed`, loudly.
- **Built and measured on arm64 only.** Nothing in the source is architecture-specific, but no
  x86_64 image has been built or tested.

### Transport and sessions

- **stdio only.** A caller that cannot start a process in the container cannot connect.
- **One process per session.** A session start costs one `docker exec` (`OPERATION.md`).
- **Closing stdin is hanging up.** The call in flight is killed and unanswered requests are
  dropped. `printf requests | docker exec -i ... mcp` therefore prints nothing; a client must
  hold stdin open until its last response. This is deliberate: with `docker exec`, end of
  input is the only signal that a caller is gone.
- **Requests in a session run one at a time.** A long `run` blocks that session. Open a
  second session for concurrency.
- **Sessions do not coordinate.** Two sessions editing one file race, and the last rename
  wins. Each replacement is still atomic.
- **Only `run` is cancellable.** `notifications/cancelled` for any other executing tool is
  ignored, and the response is sent.
- **Cancellations for ids that never arrive are remembered** for the life of the session. A
  client that sends many of them grows the session's memory.
- **The request queue is unbounded.** While a long call executes, a caller that keeps sending
  requests of up to 8 MiB each grows the session's memory without limit. The caller is trusted
  with `run`; a bound here would also delay noticing a hang-up behind a full queue.
- **A request line is capped at 8 MiB,** which bounds what one `write` or `edit` can carry.

### Tools

- **The path guard is not a security boundary.** It resolves symlinks and then checks, so a
  path swapped between check and use can escape it. It exists to catch mistakes; `run` can
  reach everything the container can.
- **View tools have no deadline of their own.** `find` and `search` are bounded by
  `MAX_WALK_ENTRIES`, `MAX_FILE_BYTES`, and the output cap, not by time. After a hang-up a
  view call in progress runs to its end before the process exits.
- **`find` and `search` skip `.git` and never follow symlinks,** and do not read `.gitignore`.
  Build output directories are searched unless the caller narrows `path` or `glob`.
- **`search` matches per line.** A pattern cannot span lines.
- **Text tools are UTF-8 only, files up to 64 MiB.** Anything else is reachable through `run`.
- **`run` keeps the head and tail of long output,** not the middle. The true size is always in
  the header.
- **A child this user cannot signal can outlive its deadline.** The group kill is sent and
  not checked; a program that changed to another uid (setuid) would ignore it and the call
  would wait for it. No such program ships in either image.
- **No process survives its call.** A caller cannot start a server in one call and use it in
  the next.
- **The glob matcher backtracks.** A pattern with many `*` against a long path is slow. The
  caller writes the pattern, and the caller already has `run`.
- **`inspect` runs `git status`** with a 10 second deadline; a slower repository reports
  `git: error(git status timed out)`. After a hang-up that git process is not killed early; it
  ends by itself or at its deadline (only `run` is cancellable).

### Init and the target

- **The orphan sweep needs PID 1.** Under `--pid host` or `docker run --init`, init is not
  PID 1, the sweep is off, and a process that leaves its group with `setsid` outlives its
  call. `inspect` reports `orphan_sweep: off`. The affected stream is returned as captured
  after one second, marked truncated.
- **The sweep kills every stray child of PID 1,** including one a concurrent session's `run`
  has not finished with if that child had already escaped its group. There is no allow list.
- **An attached target must be owned by the container user.** A tree with mixed ownership is
  checked at its root only.
- **A restart is not a sync.** A completed clone is reused as it is; nothing is fetched.
- **Marionette holds no credentials.** Cloning a private repository needs whatever git needs
  (a mounted key, an agent socket), supplied by the operator as extra launch flags.
- **Init never deletes target data.** A half-finished clone is refused on the next start with
  `target_not_empty`; the operator removes the volume.
- **A stop signal during a clone waits for the clone** (or its deadline) before init exits.

### Jitter

- **If Jitter exits, the container exits** (code 70). The restart policy brings it back.
- **`vitals` is the latest window only,** published one window late (a window is known
  complete when the next begins). There is no history; for history, point Jitter's own
  InfluxDB sink at a store with a separate Jitter.
- **Health is unhealthy for the first seconds with Jitter on,** until the first window is
  published. The image's health check has a start period for this.
- **Jitter sees what the container sees.** Without `--network host` its interfaces are the
  container's.

### Observability

- **Session events go to the session's stderr,** which is the stderr of that `docker exec`,
  not the container log. There is no central audit trail of tool calls inside the container.
- **No metrics endpoint.** Events and Jitter's own records are the only output.

</design-limits>

<deferred>

## Deferred

### A network transport

Streamable HTTP with a bearer token on a loopback bind, as a second way in.

**When:** a caller that cannot start a process (a hosted MCP client) needs to connect.
**Cost:** one module over the existing dispatcher, a token key, and a change to
`PHILOSOPHY.md` law 2 first.

### Reaching a device with no inbound SSH

AWS IoT Secure Tunneling (or any tunnel that carries SSH): the device opens the tunnel
outbound, the caller runs the local proxy, and the MCP command becomes
`ssh -p <local-port> localhost docker exec -i <container> /bin/marionette mcp`. Nothing in
Marionette changes, because the session is still a process started over SSH. Untested.

**When:** a device that cannot accept inbound SSH needs Marionette.

### Agents inside the container

A local agent with its own tools (`jq` and the like) that reduces large data in place and
returns only answers.

**When:** tool-only use on a remote device shows the caller's context filling with data it
only needs summarized.

### Running the device's own programs

A way for `run` to execute in the host's root (`chroot` or `nsenter` into a mounted `/host`),
so a remote device's own tools (`journalctl`, `ethtool`) work from the `core` image.

**When:** a device diagnostic needs a host tool the `kit` image does not ship.

### A native throughput test

A built-in sender and receiver so two Marionettes can measure a link without `iperf3`.

**When:** `iperf3` through `run` proves insufficient, or the `core` image must measure.

### More than one root

File tools over several mounted roots (code, logs) instead of one `/target`.

**When:** a device attach needs file tools on two unrelated host directories.

### A central audit log

Tool-call events collected in the container log regardless of which session made them.

**When:** more than one caller works in one container, or an operator needs a record on the
device.

### `remove` and `rename` tools

**When:** work in the `core` image (no `rm`, no `mv`) needs them.

### `.gitignore`-aware walking

**When:** searches of real repositories are dominated by ignored build output.

### x86_64 images and CI

**When:** the repository gets a remote, or a non-arm64 host needs an image.

</deferred>

<verification-gaps>

## Verification gaps

- **Remote use over SSH has not been run.** `ssh <device> docker exec -i ...` is the documented
  remote path and is composed of two things that each work; no remote device was available to
  the build, so the composition is unexercised.
- **The orphan sweep's host-safety guard is tested only as a pure function**
  (`init::is_orphan`) and by the sweep working under PID 1 (`scripts/smoke.sh`). No test runs
  init under `--pid host` to observe that it kills nothing.
- **Atomic replacement under a kill or a full disk is by construction,** not by fault
  injection: no test interrupts `replace_file` between its steps.
- **The owner check has no automated test of the refusal:** the test container runs as root
  over a root-owned tmpfs. On Docker Desktop, bind mounts appear owned by the container user,
  so the mismatch needs a Linux host to observe.
- **Measured numbers come from one machine** (`OPERATION.md` states which), through Docker
  Desktop's VM. No Linux host, no x86_64, no load.
- **The demo agent could not compile.** The `kit` image has no Rust toolchain, so a caller
  changing Rust through Marionette cannot build or test in the container; its change was
  verified afterwards by applying the commit and running the gate. A toolchain image as the
  target's container is the caller's choice of image, not a Marionette change.

</verification-gaps>

<known-defects>

## Known defects

None open.

</known-defects>
