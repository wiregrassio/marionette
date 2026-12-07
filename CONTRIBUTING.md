# Contributing

The rules below are gates, not guidelines. A change that fails one is not merged until it
passes, or until the law it violates in `docs/PHILOSOPHY.md` is changed first, with an
argument. Read that and `docs/CONVENTIONS.md` before changing anything.

## Build and test

The host needs Docker with BuildKit and nothing else. Jitter's source is needed as a checkout
on disk; the build reads it and writes nothing into it.

```sh
scripts/build.sh <jitter-checkout>                    # the gate: everything, from clean
scripts/test.sh  <jitter-checkout> [cargo test args]  # fast loop on the working tree
scripts/check.sh <jitter-checkout> [--fix]            # format and lint the working tree
```

`scripts/build.sh` is the one command that decides whether a revision is good. In order it:

1. Builds a static `jitter` from the Jitter checkout.
2. Runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`
   in the `test` stage, with tmpfs mounts at `/target` and `/run/marionette`.
3. Builds `marionette:kit` and `marionette:core`. Both copy the test stage's stamp, so
   neither can exist if step 2 failed.
4. Runs `scripts/smoke.sh` against the built images.
5. Runs `scripts/check-citations.sh`.

## Gates

1. **The contract moves first.** A change to anything `docs/INTERFACE.md` freezes (a tool
   name, a parameter, a header key, a slug, an exit code, an event, a config key, the ready
   file) edits `INTERFACE.md` in the same change and says it is breaking.
2. **One definition.** A new tool is one entry in `src/registry.rs::tools` with its
   parameter table. Nothing about a tool is written anywhere else in code. A new slug is one
   variant of `registry::Slug`.
3. **Fail loud.** No fallback value, no catch-and-continue, no retry, no degraded mode, no
   error returned as content. A new config key is required and validated in
   `src/config.rs::Config::from_lookup`.
4. **Nothing left behind.** Anything that starts a process goes through `src/proc.rs::run`.
   Anything that waits has a bound in the code path.
5. **No listener.** A change that opens a socket changes `docs/PHILOSOPHY.md` law 2 first.
6. **No new privilege.** Marionette does not raise, drop, or hide what its container was
   launched with. `unsafe` stays in `src/sys.rs`.
7. **The footprint is stated.** A new dependency or a change to the images states the size
   cost in bytes, measured with `scripts/measure.py`.
8. **The author does not write the tests.** A change comes with tests written from the
   contract by someone who did not write the change. A test that fails because the code
   contradicts the contract is a finding about the code; it is never weakened to pass.
9. **Docs are true.** A doc that describes behavior the code does not have is a defect.
   Update the doc in the same change. `scripts/check-citations.sh` must pass.

## What a change must not break

Each has a test or a build check; none rests on memory.

| Invariant | Caught by |
|---|---|
| The schema a caller sees and the validation a call passes agree for every tool | `tests/pure.rs`, the `registry__` tests |
| Every tool result follows the header and slug contract | `tests/tools.rs` |
| A `run` child's group is dead when the call returns, on every exit path | `tests/tools.rs`, the `run__` tests; `scripts/smoke.sh` |
| A session refuses to serve without a live init | `tests/process.rs`, the `gate__` tests |
| A protocol fault ends the session with exit 65 after one error | `tests/process.rs`, the `wire__` tests |
| Init refuses a target that is not a mount point | `scripts/smoke.sh` |
| The orphan sweep kills an escaped process, and only when init is PID 1 | `scripts/smoke.sh`; `tests/pure.rs` for `init::is_orphan` |
| No image exposes a port | `scripts/smoke.sh` |

## Pull requests

- One purpose per change.
- Name the gate the change comes near and how it stays inside it.
- State what was run: the full `scripts/build.sh`, or which layer.
- No em or en dashes in prose, comments, or commit messages.

## Scope

Out of scope by decision, and a design discussion before any code: a network listener, a model
or agent loop inside the container, an API proxy, credentials of any kind held by Marionette,
and a sandbox inside the container. `docs/BACKLOG.md` has each with its trigger.
