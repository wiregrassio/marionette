<purpose>
# docs/

Marionette's design documents. Each kind of fact has one home here; the root `CLAUDE.md` holds
the contract list that points into them.
</purpose>

<files>
## Files

| File | Purpose |
|------|---------|
| `PHILOSOPHY.md` | The eight laws every design choice answers to. |
| `DESIGN.md` | Mechanism and reasons: the opening problem, process topology, transport, session, registry, target, file changes, `run`, vitals, events. |
| `INTERFACE.md` | The frozen contract: process boundary, configuration, startup, ready file, MCP wire, every tool, errors, events, health, trust. |
| `OPERATION.md` | Building, launching, remote use, Jitter, reading the log, failure behavior, and measured numbers with their conditions. |
| `CONVENTIONS.md` | Layout, tooling, naming, code style, error policy, test layers, documentation and git conventions. |
| `BACKLOG.md` | Design limits, deferred work with triggers, known defects, verification gaps. |
</files>

<contracts>
## Contracts

- A change to anything `INTERFACE.md` freezes edits `INTERFACE.md` in the same change.
- Measured numbers live only in `OPERATION.md`, with their environment.
- Enforcement is cited as `src/<file>.rs::<Symbol>` or `<module>::<Symbol>`; `scripts/check-citations.sh` verifies each.
- No em or en dashes.
</contracts>
