# Briareus V1 / Analyzer-G

Native Rust MCP facade for the external Java Ghidra engine. Analyzer-G owns
project routing, public MCP tools, transfers, audit and telemetry; Ghidra
remains the only writer of its persistent analysis databases.

## Native runtime

The service's Dockerfile and both Compose definitions use Rust only. The
previous Analyzer-G Python package and its dependency lock are removed.
The external Java engine remains unchanged; the former deployed Python Bridge
is removed from the Briareus-specific external engine Compose. Ghidra Hand
is a compatibility adapter to the same Rust router.

- `engine.rs`, `dispatch.rs`, `catalog.rs`, `vocabulary.rs`: direct typed REST
  descriptors, explicit program selection, existing public tool aliases,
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
cargo fmt --check --manifest-path services/hands/analysis-g/Cargo.toml
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/analysis-g/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

The existing native analyzer CI workflow covers Analyzer-G and Analyzer-R.
The opt-in real Java acceptance is documented in [tests/README.md](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/analysis-g/tests/README.md).
The unchanged Java source (7.0.0-headless, Ghidra 12.1.3, 233 native descriptors)
has been exercised through the Rust MCP process: native project lifecycle,
program open, action listing, behavior inspection, IR, inbound links,
annotation write/clear, dry-run rollback and persistence, ELF staging,
GZF export/reimport, GAR archive/restore and temporary-file cleanup.
Default Rust tests exercise cancellation, invalid offsets, path confinement,
orphaned project storage, false-success deletion and supervisor generation
reconciliation. Catalog registration is not functional acceptance of every tool.

## Single-router topology

The Control Panel uses the semantic Analyzer-G MCP interface. The separate
Ghidra Hand uses the native-name compatibility view at `/native/mcp`.
Both views share the same project pool, leases, transfers and supervisor
state; the native-name view is restricted to the same implemented endpoints.
The external dependency Compose retains only the Java engine and
its existing data volumes, removing the Python Bridge service. The external
Ghidra source tree is unchanged.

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
with `ANALYZER_G_JOB_ROOT`. One process holds the journal's exclusive lock.
`ANALYZER_G_ALLOW_SCRIPTS=true` additionally enables `start_script_job`;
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
A running record from a previous Analyzer process becomes `outcome_unknown`,
not succeeded or cancelled. An unconfirmed worker must be recovered explicitly;
startup refuses unknown jobs until recovery is confirmed and separately
verifies the pool is idle.

## Stored scripts and job retention

The Analyzer reads stored Java source from the existing Server workspace:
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
briareus-analyzer-g --recover-worker INDEX --discard-unsaved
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

## Runtime cutover and remaining acceptance

For the operator-authorized runtime cutover, drain and stop the former Python
bridge before starting this exclusive router. The native runtime routes
both consumers to the same native process, provides managed inline and
stored scripts, retention administration, and durable operation fencing.
Container/Coolify and real consumer acceptance are separate from source checks.
On 2026-12-05, Tambov's existing Analyzer-G resource was replaced with the Rust
image from Briareus `0f929022`, with the engine-only external stack from
`6108cb3`. Both worker sessions, ELF import/analysis/decompilation, annotation
save/reopen, GZF export/import, GAR archive/restore and idle JVM recovery with
persistent readback passed through the connected Analyzer-G MCP. The semantic
router, native view and Ghidra adapter each advertised 226 tools. The three
disposable projects and four temporary workspace files were removed.
The broader #576 firmware/project-wide job acceptance remains separate and open.
Live execution of newly added job tools requires a refreshed client catalog. The native
catalog is eager; group listing/loading reports implemented tools, and
global unload is not implemented. The native runtime now supports standard
V1 discovery; isolated acceptance fixtures explicitly disable announcement.

The live legacy catalog comparison (251 names) and disposable Ghidra
acceptance catalog (226 names) share 217 names. Name overlap alone is
not full behavioral parity. The ten restored native utility and project
operations are exercised by the Java roundtrip. Deliberate replacements
include project session APIs instead of instance selection, confined
workspace transfers instead of unrestricted engine-local file paths,
durable jobs instead of direct scripts, and worker management instead
of global process shutdown. GUI cursor operations do not have a
headless equivalent. Shared repository server operations (including
check-in and repository administration) and cross-version archive
ingestion remain unverified and are not exposed by the native router.
After importing a GZF under a different project-file name, some Java
program-scoped endpoints require the actual internal program name returned by
`list_active_programs`, rather than the project-file path. Do not infer
a missing program from that selector rejection.

Ambiguous operations may leave native stages until explicit recovery.
Worker supervisor recovery is covered by deterministic protocol fixtures
and the deployed idle-worker restart/readback test above. The existing
physical production volumes were retained. No existing analyst project was
used for the cutover acceptance.
