# Briareus V1 / Ghidra

Native Rust MCP owner for the external Java Ghidra engine. Ghidra Hand
owns project routing, native tools, transfers, managed jobs, worker
supervision, audit and telemetry. Java remains the only writer of persistent
analysis databases. Analyzer-G is an independent semantic MCP decorator over
Ghidra Hand, with no engine credentials or project/control/workspace mounts.

## Native runtime

The former Python Hand and deployed Python Bridge are retired from this
topology. This is a transfer of the tested Rust engine implementation from
Analyzer-G, not a second router.

- `engine.rs`, `dispatch.rs`, `catalog.rs`: direct typed REST
  descriptors, explicit program selection, native tool names,
  bounded HTTP responses, deadlines and no automatic request replay.
- `projects.rs`, `project_storage.rs`: stable project identifiers, exclusive
  worker leases, verified create/delete and close, archive restore reconciliation,
  disable/enable and fail-closed uncertain state. The engine's native create
  can replace old project storage; read-only checks of both marker and repository
  are required before creation and after deletion. The router never writes
  project databases directly.
- `transfer.rs`: five native workspace transfer operations, bounded chunks,
  upload SHA-256 verification, download length/offset checks, locally computed
  download SHA-256 and confined atomic file publication. Failed downloads retain
  the native export; ambiguous requests retain staging and quarantine the worker.
- `supervisor.rs`: existing engine FIFO protocol for restart, stop, start and heap
  changes. Verify PID generation and idle readback before releasing routing;
  an unconfirmed command is observed rather than resent. Busy workers reject
  disruptive controls until their active operations finish or are cancelled.
- `jobs.rs`: durable managed behavior batches and opt-in inline Java script
  execution. A caller-generated UUID identifies one operation. The journal
  is synchronized before dispatch and after completion; identical retries
  return the existing record. Cancellation after dispatch quarantines the
  worker without claiming Java stopped. Restart reconciliation requires
  a different supervisor PID generation before an unknown job is released.
- `mcp.rs`, `config.rs`, `main.rs`: shared Rust private MCP runtime, audit and
  telemetry and standard V1 service discovery. The deployed runtime registers
  only after worker and listener readiness; isolated local fixtures disable discovery.

The native worker contract is `GHIDRA_MCP_WORKER_URLS` (ordered comma-separated
HTTP origins), `GHIDRA_MCP_TRUSTED_HOSTS` and `GHIDRA_MCP_AUTH_TOKEN`. Non-loopback
deployment also requires `BRIAREUS_SERVICE_TOKEN` and explicit
`GHIDRA_MCP_EXCLUSIVE_WORKERS=true`. That flag is an operator assertion, not a
distributed lock. The retired Python bridge and the native router must never route
the same workers concurrently. Startup requires an idle worker pool.

`SERVER_MOUNT_PATH` enables transfers. `FILE_UPLOAD_MAX_BYTES` defaults to 8 GiB.
Uploads use native REST staging; the old raw-upload endpoint belonged to the
Python bridge and is not required by the Rust process. The existing external
project volume (`GHIDRA_PROJECTS_VOLUME`) is mounted read-only at `/projects`
and verified against the engine's declared project root. The existing data
volume's `bridge` subdirectory (`GHIDRA_DATA_VOLUME`) is mounted at
`/run/ghidra-control` for the established supervisor protocol. No new project
storage is created by the Compose definition. Verify those volume identities,
the supported Compose subpath syntax and worker order before starting the
router. Coolify external volume names use plain variable references; the
required inputs are declared in the service environment.

## Validation

Use the frozen Cargo.lock and Rust 1.95.0:

```sh
cargo fmt --check --manifest-path services/hands/ghidra/Cargo.toml
cargo test --locked --manifest-path services/hands/ghidra/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/ghidra/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/ghidra/Cargo.toml
```

The existing native analyzer CI workflow covers Ghidra, Analyzer-G and Analyzer-R.
The opt-in real Java acceptance is documented in [tests/README.md](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/ghidra/tests/README.md).
The unchanged Java source (7.0.0-headless, Ghidra 12.1.3, 233 native descriptors)
has been exercised through the Rust MCP process: native project lifecycle,
program open, action listing, behavior inspection, IR, inbound links,
annotation write/clear, dry-run rollback and persistence, ELF staging,
GZF export/reimport, GAR archive/restore and temporary-file cleanup.
Default Rust tests exercise cancellation, invalid offsets, path confinement,
orphaned project storage, false-success deletion and supervisor generation
reconciliation. Catalog registration is not functional acceptance of every tool.

## Single-router topology

Ghidra Hand publishes one MCP endpoint at `http://ghidra-mcp-hand:8000/mcp`.
Analyzer-G consumes that endpoint and maps only public names, argument
schemas and structured result keys. Gateway keeps both existing public
service identities. The external Java engine and its existing volumes stay
unchanged. No second native view, router, or analysis database is introduced.

Session timeout settings use the existing
`project_session_settings.json` in the mounted supervisor directory.
During a legacy cutover, inspect that exact regular JSON file before startup.
The retired bridge could create it as root with mode 0600; the native Hand
runs as UID/GID 1000:1000. With the old writer stopped, verify the existing
settings and transfer only that file's ownership if necessary. Preserve its
contents and restrictive mode; never recursively change volume ownership.
Idle release saves all open programs first and closes only a confirmed
idle, successfully saved project. A failed save or ambiguous operation
does not release worker ownership.

## Managed jobs

When the supervisor directory is mounted, the job journal is stored in its
`analyzer-jobs` subdirectory. A separate existing directory can be selected
with `GHIDRA_MCP_JOB_ROOT`. One process holds the journal's exclusive lock.
`GHIDRA_MCP_ALLOW_SCRIPTS=true` additionally enables `start_script_job`;
the engine must independently authorize scripts. This is authorized Java
execution, not a sandbox or read-only guarantee.

Generate a UUID once per intended operation and retain it before submission.
Use `start_behavior_job(job_id, project_id, program, actions, timeout_seconds)`
or `start_script_job(job_id, project_id, program, code, args, timeout_seconds)`.
The behavior job budget accounts for every selected action; inline script
timeout is an outer HTTP deadline, not a Java interrupt. Scripts are serialized
across the pool. Both job types require an explicitly selected open program.

Use `job_status(job_id)`, `job_read(job_id, cursor, max_bytes)` and
`job_cancel(job_id)`. Java returns output after execution, not live stdout.
Results retain native JSON, including explicit native failures. Successful
RPC completion does not prove that every batch item succeeded. Read each
item. The journal retains up to 2 MiB of UTF-8 output per record, reports
truncation and the original size/hash, and admits at most 256 non-discarded records.
Retention maintenance is explicit; there is no automatic replay or deletion.
A running record from a previous router process becomes `outcome_unknown`,
not succeeded or cancelled. An unconfirmed worker must be recovered explicitly;
startup refuses unknown jobs until recovery is confirmed and separately
verifies the pool is idle.

## Stored scripts and job retention

Ghidra Hand reads stored Java source from the existing Server workspace:
`analysis-scripts/<project_id>/<script_name>.java`. Upload or edit these
files through the existing Server file tools. `list_scripts(project_id)`
lists candidates in that project's directory; `read_analysis_script`
returns the source and SHA-256 for review. Directory and file symlinks are
rejected. `start_stored_script_job` requires the reviewed SHA-256 and
executes that exact source snapshot through the managed inline executor.
An identical UUID retry returns the prior record even if the source has
changed. A new job with the old hash is rejected. This is source scoping,
not a Java sandbox. Existing global native scripts are not moved or
automatically trusted; review and copy any needed Java sources through
the workspace API.

Use `job_list(project_id, offset, limit)` to inspect records and capacity.
`job_discard_output(job_id, output_sha256)` explicitly removes the retained
output of a confirmed terminal job. It preserves the UUID, request
fingerprint, state and original result digest. Old UUIDs cannot be
replayed. The journal allows 256 non-discarded records and 16,384 total
identities; no automatic deletion occurs. Archive needed results before
discarding them.

## Worker recovery and shutdown

The persistent supervisor directory also holds an exclusive lock and a
durable pending-operation record per worker. The HTTP transport records
dispatch before sending the request and clears the marker only after a
complete response from the expected generation. A timeout, dropped future,
unexpected generation or interrupted supervisor command does not release
the marker. The recorded origin must match the configured worker order.

Normal shutdown stops accepting HTTP requests, stops idle release, saves
and closes confirmed unleased sessions. A failed save, busy lease or
uncertain request remains attached or fenced; shutdown does not forcibly
interrupt it. Compose allows a longer bounded stop grace period; a forced
stop can still leave recovery work.

If the process cannot start because an operation or previous session is
unresolved, first inspect the actual worker and preserve any recoverable
analysis. Only with explicit operator authorization, stop the other router
and run the same binary as a one-shot recovery command:

```sh
briareus-ghidra --recover-worker INDEX --discard-unsaved
```

This requires `GHIDRA_MCP_EXCLUSIVE_WORKERS=true` and the same configured
control directory, worker order and job journal. The command uses the
existing supervisor, holds the same exclusive locks, and never starts
the MCP listener. A previously recorded supervisor command is observed
rather than resent. An ordinary unresolved HTTP operation requires a
confirmed supervisor recovery and idle readback, not merely a different
PID. Recovery may discard unsaved analysis. A command that cannot be
confirmed remains blocked for operator inspection. The normal startup
still requires idle, available workers and never adopts an old session
by project name alone.

## Ownership cutover and acceptance

Transfer the already configured Java worker URLs, protected engine token,
trusted hosts, exclusive-ownership flag and external volume references from
the former Analyzer-G owner to Ghidra Hand. Explicitly carry over script
authorization. Retain the same physical projects/control/workspace volumes,
worker order, journal path, UUIDs, FIFO and process ownership files.
Build both images before switching; drain and stop the former owner before
starting the new Ghidra Hand. Never start both against the same workers.
After Ghidra is ready, replace Analyzer-G with the thin client. Verify both
public MCP connections and remove former owner-only inputs from Analyzer-G.

The previous single-router deployment was accepted on Tambov on 2026-12-05
(Briareus 0f929022, Java engine 6108cb3), including two-worker lifecycle,
ELF analysis, save/reopen, GZF/GAR transfers, idle JVM restart and managed
behavior/inline/stored script jobs. Those results are baseline evidence,
not acceptance of the new service boundary. The broader firmware and
project-wide analysis work in #576 is separate.

Shared repository-server operations and cross-version archive ingestion
remain unverified. When a GZF is imported under a different project-file
name, some Java endpoints require its internal program name from
`list_open_programs`, rather than the path. Do not infer missing data from
a selector rejection. Ambiguous operations may retain native stages until
explicit recovery. Do not discard existing project/session/job data.
