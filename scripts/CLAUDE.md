<purpose>
# scripts/

Operator and contributor scripts. POSIX `sh` except `measure.py`. The host needs Docker; only
`measure.py` needs anything more (Python 3.8+).
</purpose>

<files>
## Files

| File | Purpose |
|------|---------|
| `build.sh` | The gate: build Jitter, run format, lint, and tests in the `test` stage, build both images, run `smoke.sh` and the citation check. |
| `test.sh` | Run `cargo test` on the working tree in a container with tmpfs `/target` and `/run/marionette`. |
| `check.sh` | Run `cargo fmt` and clippy on the working tree in a container; `--fix` reformats. |
| `smoke.sh` | Host-level checks of the built images that need PID 1 and Docker. |
| `marionette.sh` | The launcher: `up`, `mcp`, `down`. Every `up` flag is required. Never publishes a port. |
| `demo.sh` | The demo: a contained `claude -p` agent, whose only tools are a running Marionette's, changes and commits a clone of this repo. |
| `measure.py` | Measure image size, cold start, session start, tool latency, and Jitter; prints the Markdown tables `docs/OPERATION.md` records. |
| `check-citations.sh` | Fail unless every `file::symbol` citation in the docs names a real file and symbol. |
</files>

<contracts>
## Contracts

- Every argument a script needs is required; a missing one prints usage and exits 64.
- Scripts that create containers or volumes label them and remove them on exit.
- Nothing here writes outside this repository; Jitter's checkout is read through a named build context.
</contracts>
