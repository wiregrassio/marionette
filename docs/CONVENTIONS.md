# Conventions

Repository, code, test, and documentation conventions. They are not the design law
(`PHILOSOPHY.md`), but review enforces them, and the build enforces the ones a machine can.

<layout>

## Repository layout

One crate, one binary. A library target (`src/lib.rs`) holds every module so the tests in
`tests/` can call the pure functions; `src/main.rs` only picks a subcommand.

| Path | Holds |
|------|-------|
| `src/` | The crate. One concern per file; `tools/` has one file per tool family. |
| `tests/` | Integration tests, one file per layer, and `fixtures/`. |
| `scripts/` | Operator and contributor scripts. POSIX `sh`, except `measure.py`. |
| `deploy/` | Example configuration for the bundled Jitter. |
| `docs/` | Law, mechanism, contract, operation, conventions, backlog. |

Fixed container paths are constants, each defined once: `target::ROOT`, `config::RUN_DIR`.

</layout>

<tooling>

## Language and tooling

- Rust, edition 2024, built with the toolchain image the `Dockerfile` names. The host needs
  no Rust.
- Three dependencies: `libc`, `serde_json`, `regex-lite`. A fourth needs a stated reason and a
  measured size cost. `Cargo.lock` is committed and every cargo call passes `--locked`.
- The release profile is `panic = "abort"`, `opt-level = "s"`, fat LTO, stripped, with
  overflow checks on.
- Gates, all run in containers: `cargo fmt --check`, `cargo clippy --all-targets -- -D
  warnings`, `cargo test`. `scripts/check.sh` runs the first two on the working tree,
  `scripts/test.sh` the third, and `scripts/build.sh` runs all three as the `test` stage
  that both images depend on.

</tooling>

<naming>

## Naming

- **Tools** are single lowercase verbs (`read`, `edit`, `run`). A tool's name is frozen once
  it is in `INTERFACE.md`.
- **Error slugs** are `snake_case` phrases stating the condition (`not_found`,
  `ambiguous_match`), never the remedy. They are variants of `registry::Slug` and nowhere else.
- **Events** are `snake_case` slugs. A startup failure's event name is its cause.
- **Modules** are one lowercase noun for their role. **Constants** are `UPPER_SNAKE` and carry
  their unit in the name (`TICK_MS`, `MAX_FILE_BYTES`, `VITALS_STALE_S`).
- **Config keys** are `MARIONETTE_` plus `UPPER_SNAKE`, unit last (`..._MAX_S`, `..._BYTES`).
  The ready file uses the same names in lowercase without the prefix.
- **Tests** are named as claims: `<unit>__<what_must_hold>`.

</naming>

<code-style>

## Code style

- **Functions stay short**, split at concern boundaries. A function that needs a comment to
  separate its halves is two functions.
- **Comments say why.** Every module opens with a `//!` paragraph stating what it is for and
  the one rule it keeps. Every public item has a doc comment (`missing_docs` warns, and
  warnings are denied).
- **No `unwrap` or `expect` in product code** (clippy denies both). An invariant that cannot
  fail is written as a `match` that panics with a message saying which invariant broke. Tests
  may unwrap.
- **All `unsafe` is in `src/sys.rs`**: one libc call per block, a `SAFETY` comment on each,
  behind a safe function that decides no policy.
- **One definition.** A constant, a format, or a list is defined once and derived everywhere
  else. If two places must agree, one of them computes from the other. The tool table, the
  slug set, the ready file's serializer and parser, and the child environment are the
  load-bearing cases.
- **Errors are values until the edge.** Tool handlers return `Result<Reply, Fail>`; startup
  steps return a typed stop. Only `main` functions turn them into exit codes, and only
  `registry::render` turns them into wire results.
- **No fallback values.** A value that failed to load is an error at the point it failed. The
  two places that read `/proc` best-effort for display (`inspect`) show an empty list, never
  a guess.
- **Explicit encodings.** Text is UTF-8 by statement (`String::from_utf8`), never by locale.

</code-style>

<error-handling>

## Error handling

One policy, three channels, chosen by who was wrong:

| Who was wrong | Channel | Example |
|---|---|---|
| The caller's request | JSON-RPC error; a broken protocol also ends the session | unknown tool, missing argument, malformed JSON |
| The world | Tool result with `isError: true` and a slug | file not found, deadline passed |
| Marionette | Panic, which aborts | a handler reading an undeclared parameter |

A program started by `run` that exits non-zero is none of the three: the tool worked, and the
exit code is its result.

No catch-all handlers. No error text returned as ordinary content. No retries anywhere.

</error-handling>

<tests>

## Test conventions

Four layers, because a claim is only proven across the boundary it makes a promise about.

| Layer | File | Runs | Proves |
|---|---|---|---|
| Pure | `tests/pure.rs` | In process | Parsing, validation, derivation: config, ready file, glob, paths, the registry's schema and validator agreeing, event format |
| Tools | `tests/tools.rs` | In process, against temporary directories and real child processes | Each tool's headers, bodies, truncation, slugs, atomic replacement, and that a call leaves no process behind |
| Process | `tests/process.rs` | The real binary over real pipes, with tmpfs mounts at `/target` and `/run/marionette` | Exit codes, startup checks, the ready-file gate, the wire, cancellation, hang-up, health, clone, Jitter supervision |
| Host | `scripts/smoke.sh` | Real containers from the built images | What needs PID 1 and Docker: the orphan sweep, `docker stop`, the launcher, no exposed port |

Rules:

- **Expectations come from `INTERFACE.md`,** not from reading the implementation. A test that
  fails because the code contradicts the contract is a finding about the code.
- **The author of a change does not write its tests.** Tests are written by a different agent
  from the contract (`PHILOSOPHY.md` law 8).
- **Tests run on one thread** (`--test-threads=1`): the process layer shares `/target` and
  `/run/marionette`. Each test leaves both empty and no child running. The process
  layer refuses to run, before deleting anything, unless `MARIONETTE_TEST_FIELD` is `disposable`.
- **No sleeps as synchronization.** Wait on a fact (a file exists, a line arrived) with a
  bound, so a failure is a failed assertion and not a hang.
- **Anything that can kill the harness runs in a child.**
- **Adding a test:** put it in the layer whose boundary it crosses, name it as a claim, and
  run `scripts/test.sh <jitter> --test <layer> <name>`.

</tests>

<docs>

## Documentation conventions

- Each kind of fact has one home. Law: `PHILOSOPHY.md`. Mechanism and reasons: `DESIGN.md`.
  The frozen surface: `INTERFACE.md`. Running it and measured numbers: `OPERATION.md`. Limits
  and unbuilt work: `BACKLOG.md`. A doc that needs a fact from another points to it.
- A contract names what enforces it as `` `src/<file>.rs::<Symbol>` `` or `` `<module>::<Symbol>` ``.
  `scripts/check-citations.sh` fails if a cited file or symbol does not exist.
- Every directory has a `CLAUDE.md` map: purpose, files, contracts. Reference docs fence
  their sections in light-XML tags named for the section.
- Numbers carry units and the conditions they were measured under, and live in
  `OPERATION.md`. No number that can be re-derived from the code is copied into prose.
- Shortest complete prose. No em or en dashes anywhere: docs, comments, commit messages.
- Placeholders are `SENTINEL_...` in config examples and `<angle-brackets>` in prose.

</docs>

<git>

## Git conventions

- Commit messages: an imperative subject under about 70 characters, a blank line, then what
  changed and why in prose.
- Committed: source, `Cargo.lock`, the `Dockerfile`, scripts, docs, and test fixtures.
- Ignored: `/target/`, `/.demo/` (`scripts/demo.sh` run outputs), and
  `__pycache__/`.
- No secrets in the repository or in any image layer. Marionette reads no credential.

</git>
