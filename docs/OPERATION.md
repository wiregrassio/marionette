# Operations

Building Marionette, launching it against a target, connecting a caller, running it on a remote
device, the bundled Jitter, reading its output, what failure looks like, and the measured
numbers. The contract behind every statement here is `INTERFACE.md`.

<build>

## Build

The host needs Docker with BuildKit. Nothing else: no Rust, no Python.

```sh
scripts/build.sh <path-to-a-jitter-checkout>
```

This builds a static `jitter` from that checkout (read through a named build context, never
written to), runs format, lint, and every test in the `test` stage, builds both images under
candidate tags, runs the host-level smoke checks against them, runs the two documentation
checks, and only then tags:

| Image | Contents | For |
|---|---|---|
| `marionette:core` | scratch, `/bin/marionette`, `/bin/jitter` | Minimal footprint: file tools, `inspect`, `vitals`, and `run` of whatever is mounted in |
| `marionette:kit` | alpine, the same two binaries, `git`, `iperf3`, `jq`, busybox | Real work: repositories, shell pipelines, throughput tests |

`core` has no shell and no git, so `clone:` targets need `kit`.

</build>

<launch>

## Launch

Use the launcher. It exists so the safe launch is the short one: no published port (there is
no flag for one), a read-only root filesystem, tmpfs for `/run/marionette` and `/tmp`, the
right user, and a restart policy.

```sh
# A repository by URL, or a local repository directory, cloned into a volume:
scripts/marionette.sh up --name work --clone https://example.com/org/repo.git \
    --image marionette:kit --identity "Your Name <you@example.com>" --jitter off \
    --run-timeout-max 600 --output-max 65536 --clone-timeout 300

# A directory on this machine, attached in place:
scripts/marionette.sh up --name logs --attach /var/log \
    --image marionette:kit --identity none --jitter off \
    --run-timeout-max 60 --output-max 65536 --clone-timeout 60

scripts/marionette.sh mcp  --name work      # prints the MCP server entry for a client
scripts/marionette.sh down --name work      # add --forget to remove the clone volume too
```

Every `up` flag is required. Flags after `--` go to `docker run` unchanged; that is where the
container's privileges are chosen (`--network host`, `--cap-add`, extra mounts, `--pid host`).

| Flag | Becomes |
|---|---|
| `--attach DIR` | A bind mount of `DIR` at `/target`, `MARIONETTE_TARGET=attach`, and `--user` set to `DIR`'s owner |
| `--clone SOURCE` | The volume `marionette-<name>-target` at `/target` and `MARIONETTE_TARGET=clone:SOURCE`. A local directory is mounted read-only at `/source` and cloned from there. |
| `--identity` | `MARIONETTE_GIT_IDENTITY` |
| `--jitter FILE` | `FILE` mounted read-only and `MARIONETTE_JITTER` pointing at it; `off` for none |
| `--run-timeout-max`, `--output-max`, `--clone-timeout` | The three limit keys |

`up` returns when `marionette health` succeeds, or prints the container's last log lines and
fails.

### Launching by hand

The launcher is a convenience over one `docker run`. The requirements, if you write your own:

- A mount at `/target`. Init exits 69 with `event=target_not_mounted` without one.
- A writable `/run/marionette` (a tmpfs is right: everything in it is rebuilt at start).
- All six `MARIONETTE_*` variables (`INTERFACE.md`, Configuration). Init exits 78 and names
  the first one that is missing or invalid.
- For an attached directory, `--user` equal to the directory's owner. Init exits 69 with
  `event=target_owner_mismatch` otherwise, naming both uids.
- No `--publish`. There is nothing listening.
- No `--init`. Marionette is the init; with another init in front, the orphan sweep is off.

</launch>

<connect>

## Connect a caller

A session is a process: `docker exec -i <container> /bin/marionette mcp`. An MCP client is
configured with that command. `scripts/marionette.sh mcp --name <name>` prints the entry:

```json
{"mcpServers":{"marionette-work":{"command":"docker","args":["exec","-i","marionette-work","/bin/marionette","mcp"]}}}
```

Who may connect is whoever may run `docker exec` on that host. A session lasts while its stdin
is open; closing stdin hangs up, kills a `run` in flight, and ends the process.

A caller's first call should be `inspect`: it reports the target, its git state, the user and
capabilities the container has, which programs exist, and the limits.

### Remote devices

On the device, install Docker, load the image, and launch a container that mounts what the
caller should work on. On the laptop, the MCP command goes through SSH:

```sh
scripts/marionette.sh mcp --name work --ssh device-hostname
```

```json
{"mcpServers":{"marionette-work":{"command":"ssh","args":["device-hostname","docker","exec","-i","marionette-work","/bin/marionette","mcp"]}}}
```

SSH supplies authentication, encryption, and revocation. Marionette opens no port on the
device. With an SSH control master, later sessions reuse one connection. This path has not
been run against a real device yet (`BACKLOG.md`, Verification gaps).

What a caller can do on a device is what the container was launched with:

| To let a caller | Launch with |
|---|---|
| Read the device's logs | `--attach /var/log`, or an extra `--mount type=bind,src=/var/log,dst=/target/logs,readonly` |
| See the device's interfaces, drops, and errors | `-- --network host` |
| Run a throughput test | `-- --network host`, then `run ["iperf3", "-c", "<peer>", "-J"]` |
| Capture packets or change links | `-- --network host --cap-add NET_ADMIN --cap-add NET_RAW` |
| See the device's processes | `-- --pid host` (the orphan sweep turns off; `inspect` says so) |

A program that is denied a privilege says so in its own output, which `run` returns unaltered.

</connect>

<jitter>

## Jitter

Both images carry a static Jitter. To run it:

1. Copy `deploy/jitter.example.toml`, fill every `SENTINEL_` value, keep `sink.kind = "stdout"`.
2. Validate it on the kernel it will run on. Jitter refuses a config that names a source the
   kernel lacks, and says which:

   ```sh
   docker run --rm -v "$PWD/jitter.toml:/j.toml:ro" --entrypoint /bin/jitter marionette:kit check /j.toml
   ```

3. Launch with `--jitter jitter.toml`.

Init starts Jitter, reads its records, and publishes each completed one-second window. The
`vitals` tool returns the latest window as a table and as `structuredContent`; `prefix`
narrows it (`system.cpu`, `system.network`, `jitter.self`).

Things to know:

- CPU, memory, pressure, and disk collectors read host-wide kernel files, so they describe
  the device. The network collector reads the container's interfaces unless the container
  shares the host's network namespace.
- If Jitter exits, init exits 70 and the restart policy restarts the container. Jitter treats
  a kernel source that disappears as fatal by design.
- `marionette health` is unhealthy until the first window is published, a few seconds after
  start. The image's health check allows for it.
- Docker Desktop's VM kernel has no `/proc/schedstat` and no thermal zones; disable `sched`
  and `thermal` there. `jitter check` reports exactly this.

</jitter>

<reading>

## Reading it

**The container log** (`docker logs <container>`) holds init's events and Jitter's own lines.
A healthy start is three or four lines ending in `event=ready`. Every abnormal exit is
preceded by one `level=error` line whose event name is the cause.

| Event | Meaning |
|---|---|
| `ready` | Config valid, target acquired, serving. Fields say the target mode, whether init is PID 1, whether Jitter is on. |
| `clone_started`, `clone_done` | A clone into an empty volume, with its duration. |
| `orphan_killed` | A process escaped its call's process group and init killed it. Names the pid and command. |
| `stopping` | A stop signal arrived; init is exiting 0. |
| `config_invalid` | Exit 78. Names the key and the reason. |
| `target_not_mounted`, `target_owner_mismatch`, `target_not_empty`, `clone_failed`, `clone_timeout` | Exit 69. The target could not be acquired; the detail says what to change. |
| `jitter_exited`, `vitals_relay_failed`, `orphan_sweep_failed` | Exit 70. Something init supervises is gone. |

**A session's events** go to the stderr of its `docker exec`, which the MCP client keeps. One
`tool_call` line per call: tool, request id, ok, slug, duration, result bytes. Arguments and
file contents are never logged.

**Health:** `docker exec <container> /bin/marionette health` prints `ok` or
`unhealthy: <slug>: <detail>`. Docker's own health status runs the same command every 10 s.

</reading>

<failure>

## Failure and restart

| Event | What happens | What the caller sees |
|---|---|---|
| A tool cannot do its job | Nothing else is affected | `isError: true`, a slug, a detail |
| The caller sends a malformed call | Nothing else is affected | A JSON-RPC error |
| The caller breaks the protocol | That session exits 65 | One error, then EOF |
| A session hits a broken invariant | That session aborts | EOF |
| The caller disconnects | Its `run` in flight is killed, the session exits 0 | Nothing |
| A `run` passes its deadline | Its process group is killed | `error: timed_out` with the output so far |
| A process escapes its group | Init kills it within one tick | `orphan_killed` in the container log |
| Jitter exits | Init exits 70; the container restarts | Sessions end; new ones start clean |
| `docker stop` | Init kills Jitter, removes the ready file, exits 0 | Sessions end |
| The container restarts | A cold start: config revalidated, target rechecked, run directory rebuilt | New sessions only |

Nothing is reconciled on restart, because nothing is remembered. The target volume is the one
thing that persists, and a restart neither fetches nor resets it. A clone that was interrupted
is refused on the next start with `target_not_empty`; remove the volume
(`scripts/marionette.sh down --name <name> --forget`) and launch again.

Sessions in one container do not coordinate. Two callers editing the same file race; each
replacement is atomic and the last one wins.

</failure>

<measured>

## Measured numbers

One run of `scripts/measure.py`, 2026-11-16, at the revision that carries this section.

| Condition | Value |
|---|---|
| Host | Apple M4, 10 cores, 16 GB, macOS 15.7.2 |
| Docker | Docker Desktop, engine 29.9.2, linuxkit VM kernel 7.0.14, arm64, 10 CPUs and 7.7 GiB given to the VM |
| Image | `marionette:kit`, read-only root, tmpfs `/run/marionette`, target on a fresh named volume |
| Config | attach mode, `MARIONETTE_OUTPUT_MAX_BYTES=65536`, Jitter off except in the last table |
| Load | Idle laptop, nothing pinned or isolated |

These are a laptop's numbers through Docker Desktop's VM and pipe relay. They show the order of
magnitude and nothing finer; a device will differ. Latency is wall time seen by the caller
through `docker exec -i`, so it includes Docker's relay in both directions.

### Sizes

| Artifact | Bytes | MB |
|---|---:|---:|
| image `marionette:core` | 3048511 | 3.05 |
| image `marionette:kit` | 37744573 | 37.74 |
| binary `/bin/jitter` | 1249976 | 1.25 |
| binary `/bin/marionette` | 790872 | 0.79 |

### Cold start (10 fresh containers, attach mode, Jitter off)

| Measure | p50 ms | p95 ms | max ms |
|---|---:|---:|---:|
| `docker run` to first answered `initialize` (host) | 107.83 | 120.94 | 120.94 |
| container start to `event=ready` (Docker log timestamps) | 33.34 | 42.30 | 42.30 |

### Session start (30 sessions against one container)

| Measure | p50 ms | p95 ms | max ms |
|---|---:|---:|---:|
| `docker exec` to answered `initialize`, then close | 31.67 | 35.30 | 35.73 |

### Tool call latency (200 calls each, one session, host round trip)

| Call | p50 ms | p95 ms | max ms |
|---|---:|---:|---:|
| ping (no tool) | 0.22 | 0.25 | 0.33 |
| inspect | 0.71 | 2.72 | 23.21 |
| list | 0.26 | 0.31 | 0.39 |
| read (1 KB file) | 0.28 | 0.32 | 0.46 |
| search | 0.37 | 0.41 | 0.43 |
| write (1 KB, atomic, fsync) | 1.00 | 1.34 | 1.82 |
| edit (1 KB file, atomic, fsync) | 1.06 | 1.44 | 1.80 |
| run ["true"] | 0.57 | 0.99 | 9.96 |

init resident memory: `696 kB`

### Jitter inside (30 one-second windows)

| Measure | Value |
|---|---:|
| windows observed through `vitals` | 30 |
| records per window | 58 |
| Jitter CPU, median of window medians, percent of one CPU | 0.64 |
| Jitter resident memory, max, MB | 0.97 |
| Jitter wake-up lateness, median of window medians, microseconds | 7629 |
| `marionette health` with Jitter on | ok |

### Reading the numbers

- **Footprint.** The `core` image is 3.05 MB: a 0.79 MB `marionette` and a 1.25 MB `jitter`.
  `kit` adds alpine, git, iperf3, and jq for 34.7 MB more. Init holds about 700 kB resident.
- **Cold start** is dominated by Docker creating the container. Init itself is ready about
  35 ms after the container starts.
- **A session costs about 32 ms to open,** which is one `docker exec`. Over SSH, add the SSH
  connection (or nothing, with a control master).
- **A tool call costs well under a millisecond** at the median once the session is open.
  `write` and `edit` take about one, because each syncs the file and its directory. The tails
  (`inspect` at 23 ms max, `run` at 10 ms max in this run) are single outliers on an unpinned
  laptop, not a pattern across runs.
- **Jitter** emitted 58 records a window with the example config minus `sched`, at 0.64 % of
  one CPU and under 1 MB resident. Its wake-up lateness here (5 to 8 ms median across three
  runs) is the Docker Desktop VM's timer, not the device figure; Jitter's own README has
  bare-metal numbers.
- **Not measured:** x86_64, a Linux host without a VM, a remote session over SSH, cold start
  in `clone:` mode against a network remote, and anything under load.

</measured>
