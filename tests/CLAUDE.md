<purpose>
# tests/

Integration tests, one file per layer, run by `scripts/test.sh` and by the `test` build stage.
Written from `docs/INTERFACE.md` by agents that did not write the code under test.
</purpose>

<files>
## Files

| File | Purpose |
|------|---------|
| `pure.rs` | Parsing, validation, derivation: config, ready file, glob, path resolution, registry schema against validator, events, inspect helpers, stat parsing, the vitals relay. |
| `tools.rs` | Each tool in process against temporary directories and real child processes: headers, bodies, truncation, slugs, atomic replacement, no process left behind. |
| `process.rs` | The real binary over real pipes: exit codes, startup checks, the ready-file gate, the MCP wire, cancellation, hang-up, health, clone, Jitter supervision. |
</files>

<subdirectories>
## Subdirectories

| Directory | Purpose |
|-----------|---------|
| `fixtures/` | `jitter.minimal.toml`: the smallest Jitter config that runs in any Linux container. |
</subdirectories>

<contracts>
## Contracts

- Expectations come from the contract, never from reading the implementation.
- One thread (`--test-threads=1`): the process layer shares `/target` and `/run/marionette`, and every test leaves both empty and no child running.
- Every process test panics before deleting anything unless `MARIONETTE_TEST_FIELD=disposable` declares those two paths scratch; `scripts/test.sh` and the `Dockerfile` test stage set it.
- A test that fails because the code contradicts the contract is kept as written and reported.
- What needs PID 1 or Docker is not here; it is in `scripts/smoke.sh`.
</contracts>
