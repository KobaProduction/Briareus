# Ghidra Hand validation

Run `cargo test --locked --manifest-path services/hands/ghidra/Cargo.toml`
for the native project, routing, fence, job, script and transfer fixtures.
The full two-Hand Java acceptance lives in
[Analyzer-G tests](../../analysis-g/tests/README.md); both private MCP
endpoints must be separate, and Ghidra alone owns the disposable engine
and storage. Never use live project roots for the fixture.

The `native_lifecycle` integration tests for autosave and idle close use
the isolated PostgreSQL and Valkey fixture in `rust-analyzer.yaml`.
Run them serially with `--test native_lifecycle -- --ignored --test-threads=1`
because they share the scheduler owner. They exercise real deadlines
against simulated native worker responses.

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

The extended project-sweep regressions exercise exact program selection,
forced reanalysis, recovered-entry readback, successful-row reuse within
incomplete artifacts, retained partial output on unknown RPC outcomes
and rejection of unconfirmed resume. Candidate GUID pairs are refreshed
and checked after reopen before export. Real engine tests must prove
native property-map persistence and no invented call XREFs.

The crash-snapshot fixture captures a journal-confirmed prefix during a
blocked function, then reconstructs an interrupted job in the disposable
journal. It rejects resume before generation proof and reuses only the
confirmed rows after recovery, even when the file contains a later tail.
Static service relations are a distinct evidence category and must be
read back before export.

The firmware project-job fixtures exercise one stage for multiple native
executable sections, exact scoped analysis, UUID deduplication, verified
module reuse on a new UUID, confirmed per-section rejection, unknown
native outcomes, digest/count admission, cooperative cancellation and
failure before analysis on an import/open identity mismatch. These mocks
do not establish full native FV parsing or real firmware coverage.

UEFI typing job fixtures check apply/readback, independent progress on
unresolved modules, fencing unknown outcomes and refusal to continue on
a changed signature digest. The opt-in Analyzer-G firmware acceptance
also exercises actual IA32 PEIM and X64 DXE native imports, entry typing,
save/reopen and idempotent repetition.

GUID discovery fixtures check prerequisites, verified saved evidence,
preserved partial scope, and refusal to continue on a changed digest.
The native engine regression uses known GUID bytes with synthetic
native data references and confirms that conflicting and unreferenced
data are preserved.

The extended native recovery contract also reports newly decoded
entries; native regression tests exercise stock disassembly of a
referenced undefined x86 entry, protected data and transaction rollback
on a missing body boundary. Real firmware-utils inventory is additionally
tested on 265 synthetic executable sections, not the AAX99018 corpus.

Existing-firmware binding tests verify a complete preflight, exact scope and
native identities, preservation of existing program paths, idempotent binding,
and an explicit incomplete-analysis outcome for missing executable mappings.
