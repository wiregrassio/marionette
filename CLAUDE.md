# Marionette

An MCP server in a container for working on a target from inside it: one static Rust binary
that is the container's init and its stdio tool server, nine single-verb tools over `/target`,
no listening socket, Jitter packaged alongside.

## Contracts

1. **Linux only.** `/proc`, pidfd, process groups, parent-death signals. A non-Linux build
   fails at `src/lib.rs::compile_error!`.
2. **No listening socket.** The transport is stdio, reached by starting `marionette mcp` in the
   container. The source contains no listener and the `Dockerfile` exposes no port. A new
   transport changes `docs/PHILOSOPHY.md` law 2 first.
3. **One tool table.** `src/registry.rs::tools` is the only list of tools. The `tools/list`
   schema (`Tool::describe`) and argument validation (`Tool::validate`) both derive from each
   tool's `params`. A handler that reads a parameter it did not declare panics
   (`Args::value`).
4. **Nine tools, names frozen:** `inspect`, `list`, `read`, `find`, `search`, `write`, `edit`,
   `run`, `vitals`. Header keys and error slugs are frozen in `docs/INTERFACE.md`; the slug set
   is `src/registry.rs::Slug`.
5. **Every config key is required; no defaults.** Six keys plus `PATH`, validated once in
   `src/config.rs::Config::from_lookup`. Unset, empty, or `SENTINEL_`-prefixed is exit 78.
6. **Sessions read only the ready file.** `src/config.rs::Ready` has one serializer (`render`)
   and one parser (`parse`). `Ready::load_live` requires the named init to be alive with the
   recorded start time; `src/session.rs::main` and `src/health.rs::check` both go through it.
7. **`/target` must be a mount point, and an attached target must be owned by the container
   user.** `src/target.rs::acquire`, before the ready file is published.
8. **Init never deletes target data.** A non-empty volume that is not a completed clone of the
   configured source is refused: `src/target.rs::clone`.
9. **Every file tool resolves its path through `src/target.rs::resolve`,** which lets the
   kernel resolve symlinks and `..`. It is a guard against mistakes, not a security boundary;
   `run` is unrestricted by design. Every name shown to a caller goes through
   `src/target.rs::escape`.
10. **File replacement is atomic.** `write` and `edit` both commit through
    `src/tools/change.rs::replace_file` (temporary file, fsync, rename, directory fsync).
11. **A tool call leaves no process behind.** `src/proc.rs::run` is the only place a child is
    started for a tool: own session, stdin `/dev/null`, parent-death signal
    (`src/sys.rs::isolate`), group kill on every exit path.
12. **The orphan sweep runs only when init is PID 1.** Guarded inside
    `src/init.rs::sweep_orphans` itself. Anywhere else the children of PID 1 belong to the
    host.
13. **A `run` child's environment is built from nothing.** `src/tools/run.rs::child_env`.
14. **Failures use the error channel.** A malformed call is a JSON-RPC error; a tool that could
    not do its job is `isError: true` with a slug (`src/registry.rs::render`); a broken
    invariant aborts (`panic = "abort"` in `Cargo.toml`). No tool returns an error as content.
15. **Requests execute one at a time, in arrival order.** `src/session.rs::serve`. End of input
    kills a `run` in flight, lets any other tool finish the step it is in, and answers nothing.
    Whether a tool can be killed mid-call is its `cancellable` field in the tool table.
16. **All `unsafe` is in `src/sys.rs`**, one libc call per block, each with a `SAFETY` comment.
17. **The images cannot be built unless format, lint, and every test pass.** Both final stages
    copy the `test` stage's stamp: `Dockerfile`. `scripts/build.sh` gives an image its final
    tag only after the host-level smoke checks pass on it. The process tests refuse to run
    unless `MARIONETTE_TEST_FIELD=disposable` declares `/target` and `/run/marionette` scratch.
18. **Dependencies are locked.** `Cargo.lock` is committed and every cargo invocation in the
    `Dockerfile` passes `--locked`.
19. **No em or en dashes** in docs, comments, or commit messages.

## Build and test

```sh
scripts/build.sh <path-to-jitter-checkout>
```

One command, containers only. It runs `cargo fmt --check`, `cargo clippy -D warnings`, and
`cargo test` in the `test` stage, then produces `marionette:core` and `marionette:kit`.

## Files

| File | Purpose |
|------|---------|
| `Cargo.toml`, `Cargo.lock` | The crate, its three dependencies, and the locked graph. |
| `Dockerfile` | Stages: `toolchain`, `jitter-build`, `source`, `build`, `test` (the gate), `core`, `kit`. |
| `README.md` | Human introduction and quick start. |
| `LICENSE` | MIT. |
| `CONTRIBUTING.md` | The gates a change passes and what it must not break. |
| `rustfmt.toml` | Formatter configuration. |

## Subdirectories

| Directory | Purpose |
|-----------|---------|
| `src/` | The crate: `main.rs` (subcommands), `config.rs`, `target.rs`, `init.rs`, `session.rs`, `registry.rs`, `proc.rs`, `glob.rs`, `log.rs`, `sys.rs`, `health.rs`, and `tools/` (one file per tool family). |
| `tests/` | Process-level and contract tests, run inside the `test` build stage. |
| `scripts/` | `build.sh` (the one build command), `test.sh`, `check.sh`, `smoke.sh`, `marionette.sh` (launcher), `demo.sh`, `measure.py`, `check-citations.sh`. |
| `deploy/` | Example Jitter configs for the bundled monitor. |
| `docs/` | `PHILOSOPHY.md` (law), `DESIGN.md` (mechanism), `INTERFACE.md` (frozen contract), `OPERATION.md` (running it, measured numbers), `CONVENTIONS.md`, `BACKLOG.md`. |
