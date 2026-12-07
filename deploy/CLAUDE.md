<purpose>
# deploy/

Example configuration for the Jitter binary both images carry.
</purpose>

<files>
## Files

| File | Purpose |
|------|---------|
| `jitter.example.toml` | A complete Jitter config with a stdout sink. Every value an operator must set is `SENTINEL_...`; Jitter refuses to start until they are filled. |
</files>

<contracts>
## Contracts

- The sink must be `stdout`: init reads Jitter's records from its pipe.
- Validate a filled copy with `jitter check` on the kernel it will run on (`docs/OPERATION.md`).
</contracts>
