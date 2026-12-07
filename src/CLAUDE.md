<purpose>
# src/

The marionette crate: one library (`lib.rs`) and one binary (`main.rs`). The library holds
every module so tests can reach the pure functions.
</purpose>

<files>
## Files

| File | Purpose |
|------|---------|
| `main.rs` | Subcommand dispatch (`init`, `mcp`, `health`, `version`) and exit. |
| `lib.rs` | Module list and the Linux-only compile guard. |
| `config.rs` | The six required keys, their validation, and the ready file (one serializer, one parser, `load_live`). |
| `target.rs` | Mount check, owner check, clone acquisition, and `resolve`, the path guard every file tool uses. |
| `init.rs` | Startup steps, Jitter supervision and vitals relay, reaping, the orphan sweep, stop handling. |
| `session.rs` | The MCP session: line framing, lifecycle, ordered execution, cancellation, hang-up. |
| `registry.rs` | The tool table, parameter kinds, schema derivation, validation, slugs, result rendering, the in-flight record. |
| `proc.rs` | Child processes: own group, deadline by pidfd, bounded capture, group kill. |
| `glob.rs` | The glob matcher for `find` and `search`. |
| `log.rs` | The one event writer and RFC 3339 formatting. |
| `sys.rs` | Every `unsafe` block: one libc call each. |
| `health.rs` | The health check. |
</files>

<subdirectories>
## Subdirectories

| Directory | Purpose |
|-----------|---------|
| `tools/` | Tool handlers: `inspect.rs`, `view.rs` (`list`, `read`, `find`, `search`), `change.rs` (`write`, `edit`), `run.rs`, `vitals.rs`. |
</subdirectories>

<contracts>
## Contracts

- A tool exists only as an entry in `registry::tools`; handlers never parse raw arguments.
- Only `proc::run` starts a tool's child process; only `sys.rs` contains `unsafe`.
- Only `main` functions produce exit codes; only `registry::render` produces wire results.
- No `unwrap` or `expect`; an impossible state panics with a message, and panic is abort.
</contracts>

<dependencies>
## Dependencies

`session` uses `registry`, `config`, `target`, `log`. `registry` uses `tools`. `tools` use
`target`, `proc`, `glob`, `config`, `sys`, `log`. `target` uses `config`, `proc`, `registry` (its failure type), `sys`, `log`.
`init` uses `config`, `target`, `sys`, `log`, `tools::vitals`. `health` uses `config`, `target`, `tools::vitals`. `proc` uses `sys`.
Nothing depends on `session`, `init`, or `health` except `main`.
</dependencies>
