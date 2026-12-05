# Ghidra Hand validation

Run `cargo test --locked --manifest-path services/hands/ghidra/Cargo.toml`
for the native project, routing, fence, job, script and transfer fixtures.
The full two-Hand Java acceptance lives in
[Analyzer-G tests](../../analysis-g/tests/README.md); both private MCP
endpoints must be separate, and Ghidra alone owns the disposable engine
and storage. Never use live project roots for the fixture.

The project-sweep fixtures (`native_project_jobs.rs`) cover recursive
inventory, program limits, preservation of existing handles, skip/failure
accounting, verified save/reopen, cursor checkpoints, UUID deduplication,
cooperative cancellation, native timeout and malformed-response fencing.
The actual Java acceptance must use a disposable project containing at
least one not-yet-analyzed and one already-analyzed program, with no open
program handles. Check that the advertised tool runs once, both programs
are verified, only the incomplete one is analyzed, and reopening preserves
the native flag and function count. This does not establish full C coverage
or firmware recovery.

The C-export and resume fixtures check exact native address identity,
per-function failures, artifact SHA-256, invalidation after changed
identity/output and the optional direct-call stage. Disposable ELF
acceptance through both Rust Hands is required in addition to mocks;
firmware corpus and indirect-call discovery are separate acceptance.

The idle-worker reconciliation fixtures check transient read-only failures,
PID changes during probes, storage mismatches, cancelled probes, unknown
native sessions and preservation of active assignments and durable
mutation fences across an unsolicited process replacement. Real rollout
acceptance must verify the public inventory after a drained engine restart
without issuing a supervisor recovery command.
