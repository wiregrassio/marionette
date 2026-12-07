# Marionette

Marionette is a container you hand a target to. It serves MCP tools for working on that target
from the inside, so a caller (an agent on a laptop) can read, search, edit, run programs, commit,
and check the host's vitals without ever touching the files directly, and without shipping data
home to look at it.

The target is a repository URL or a directory. It is cloned into a volume or mounted in place.
The caller gets nine tools and nothing else.

## Why it is shaped this way

The design question was: *how would you perform laparoscopic surgery on a repository inside a
container?* The patient stays closed, everything goes through a few small ports, each
instrument does one thing, the camera is the only truth, nothing is left inside, and the field
is set before the first cut. `docs/DESIGN.md` works that through. The short form:

- **No port.** The transport is MCP over stdio. A session is a process started in the
  container: `docker exec -i` locally, `ssh <device> docker exec -i` remotely. There is no
  listener to expose, no token to leak, no TLS to configure.
- **Nine single-verb tools, defined once:** `inspect`, `list`, `read`, `find`, `search`,
  `write`, `edit`, `run`, `vitals`. The schema a caller sees and the validation a call passes
  are both derived from one table.
- **The view never lies.** A failure is an error with a stable slug, never text that looks
  like a result. Anything cut says it was cut and how to get the rest.
- **Nothing is left behind.** Every `run` has a deadline and its own process group. When the
  call ends, by exit, timeout, cancellation, or the caller hanging up, the group is killed.
  Marionette is the container's init, and it kills anything that escapes.
- **Files change atomically.** `write` and `edit` replace a file by temporary file, fsync,
  and rename.
- **The container is the boundary.** What a caller can do is what the container was launched
  with. `inspect` reports it; nothing is added and nothing is hidden.
- **Tools only.** No model runs inside the container and it holds no API key. The caller is
  the brain.
- **Jitter is on board.** A static [Jitter](https://github.com/wiregrassio/jitter) binary
  ships in the image, so a caller can read a device's CPU, memory, pressure, network, and disk
  telemetry through `vitals` on a machine that never had it installed.

## Quick start

The host needs Docker. Building also needs a Jitter checkout on disk.

```sh
scripts/build.sh ../jitter        # format, lint, tests, images, smoke checks; one command

scripts/marionette.sh up --name work --clone https://example.com/org/repo.git \
    --image marionette:kit --identity "Your Name <you@example.com>" --jitter off \
    --run-timeout-max 600 --output-max 65536 --clone-timeout 300

scripts/marionette.sh mcp --name work     # the MCP server entry for your client
```

Every launcher flag is required; there are no defaults. For a remote device, add
`--ssh <host>` to the `mcp` command. `docs/OPERATION.md` covers attaching a directory, remote
devices, privileges, and Jitter.

## The tools

| Tool | Does |
|---|---|
| `inspect` | Reports the target, its git state, the container's user, capabilities, interfaces, available programs, and limits |
| `list` | One directory: kind, size, name |
| `read` | A text file, whole or by line range, with the continuation stated |
| `find` | Regular files whose path matches a glob |
| `search` | Lines matching a regular expression, with what was skipped counted |
| `write` | Creates or atomically replaces a file |
| `edit` | Replaces an exact string, which must occur once unless told otherwise |
| `run` | Runs a program by argument vector under a deadline; no shell implied |
| `vitals` | Jitter's latest one-second window as a table and as structured JSON |

Git is a program: a caller commits with `run` and `["git", "commit", ...]`.

## Images

| Image | Contents |
|---|---|
| `marionette:core` | scratch plus two static binaries (`marionette`, `jitter`) |
| `marionette:kit` | alpine plus the same binaries, `git`, `iperf3`, `jq` |

Measured on an Apple M4 laptop through Docker Desktop (arm64), idle; conditions and full
tables are in `docs/OPERATION.md`:

| Measure | Value |
|---|---:|
| `marionette:core` image | 3.05 MB |
| `marionette:kit` image | 37.7 MB |
| `marionette` binary, static | 0.79 MB |
| Init resident memory | about 700 kB |
| `docker run` to first answered request | 108 ms p50 |
| Opening a session | 32 ms p50 |
| Tool call round trip (`read`, `list`, `run ["true"]`) | 0.3 to 0.6 ms p50 |
| `write` or `edit`, atomic with fsync | 1.0 to 1.1 ms p50 |
| Jitter inside: CPU, resident memory | 0.64 % of one CPU, under 1 MB |

## Platform

Linux containers, kernel 5.3 or newer. Built and measured on arm64. Rust, three dependencies
(`libc`, `serde_json`, `regex-lite`), no async runtime.

## Documentation

| Document | Contents |
|---|---|
| `docs/PHILOSOPHY.md` | The eight laws |
| `docs/DESIGN.md` | Mechanism and reasons |
| `docs/INTERFACE.md` | The frozen contract: configuration, wire, tools, errors, events |
| `docs/OPERATION.md` | Build, launch, remote use, Jitter, failure behavior, measured numbers |
| `docs/CONVENTIONS.md` | Code, test, and documentation conventions |
| `docs/BACKLOG.md` | Design limits, deferred work, verification gaps |
| `CONTRIBUTING.md` | The gates a change passes |

## License

MIT. See `LICENSE`.
