# Briareus V1 / Ghidra

Native Rust MCP owner for the external Java Ghidra engine. Ghidra Hand
owns project routing, native tools, transfers, managed jobs, worker
supervision, native job evidence and telemetry. Java remains the only writer of persistent
analysis databases. Analyzer-G is an independent semantic MCP decorator over
Ghidra Hand, with no engine credentials or project/control/workspace mounts.

For direct Control Panel reads, command admission and cache invalidation,
see [Ghidra panel REST](../../../docs/hands/ghidra-panel-rest.md).

## Semantic annotations and coverage

Ghidra Hand owns the schema, evidence checks, retry handling and coverage
calculation. Analyzer-G maps the same operations to its selected vocabulary.

- Call `project_statistics` for one open project. Scope with `tree` or exact
  `paths`, omit superseded builds with `exclude_paths`, supply known
  `reference_paths` and use `deduplicate` for identical executables. Check
  `complete` and `unavailable`. Coverage counts eligible functions with
  valid managed annotations. `named_percent` includes other semantic names.
  For both project and module totals, `all_covered` and `all_coverage_percent`
  include valid annotations on entries and forwarders. `special_covered`
  counts these additional functions once. The existing `coverage_percent`
  still uses only eligible functions. The panel defaults to the whole project
  unless folder scope is explicitly enabled.
- Use `read_function_evidence` to inspect the existing name and evidence.
  For an authorized edit use `annotate_function`. Supply `project_id`,
  `program`, `address`, `expected_native_name`, unsuffixed semantic
  `name`, `description`, `confidence` and `evidence` with `kind` and
  `reference`. Replacing an unmanaged comment requires explicit opt-in.
  A traced annotation requires a matching event in a saved Debugger trace.
- Use `batch_annotate_functions` for 1–128 edits on one exact open program
  path with the matching `file_id` from the snapshot. Put the common
  `project_id` and `program` on the envelope. Supply a fresh lowercase UUID
  as `request_id`. Each item carries the remaining single-edit fields.
  Obtain permission for the save, including other changes in this program.
  Inspect every result and `saved`. After a timeout reconcile only with
  the same UUID and input. Even a fully rejected batch records its UUID.
  Use a fresh UUID for any revised decision.

The Java provider exposes three private transport descriptors. Only the
Ghidra Hand calls them. The public catalog requires support for paged
snapshots and conditionally applied slices before enabling batch writes.
Each slice compares both attempted and applied indices before changing
anything. After an interrupted batch, a prior conflict remains rejected
under the same UUID. Review the current annotation before submitting a
new request. Native transactions verify both name and comment, and check
the entire saved event proof again for traced edits. A final save records
the UUID, request digest and per-item decisions in the program's Briareus
options. A completed retry verifies the saved rows without saving again.
Between slices of up to 16 edits the worker is available to other calls.
Autosave can recover pending edits between slices when enabled.

A scan fixes the selected paths and file identities at its start.
`started_ms` and `observed_ms` bound a rolling observation in Unix
milliseconds. Changes to different modules can appear at different times.
The Hand accumulates partial counters until the module's final page.
A change during a scan discards the incomplete prefix. The bounded cache
checks the file identity, timestamp, version and length. Active programs
and saved-trace dependencies are rechecked. `snapshot_version` hashes the
scope and results independently of cache hits and page boundaries.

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
- `transfer.rs`: native workspace transfer operations, bounded chunks,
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
  return the existing record. Native cancellation is confirmed by the worker.
  A missing receipt leaves the worker quarantined. Restart reconciliation requires
  a different supervisor PID generation before an unknown job is released.
- `mcp.rs`, `config.rs`, `main.rs`: shared Rust private MCP runtime and
  native telemetry and standard V1 service discovery. The deployed runtime registers
  only after worker and listener readiness; isolated local fixtures disable discovery.

The native worker contract is `GHIDRA_MCP_WORKER_URLS` (ordered comma-separated
HTTP origins), `GHIDRA_MCP_TRUSTED_HOSTS` and `GHIDRA_MCP_AUTH_TOKEN`. Non-loopback
deployment also requires `BRIAREUS_SERVICE_TOKEN` and explicit
`GHIDRA_MCP_EXCLUSIVE_WORKERS=true`. That flag is an operator assertion, not a
distributed lock. The retired Python bridge and the native router must never route
the same workers concurrently. Startup requires an idle worker pool.

Explicit tool discovery (including MCP `tools/list`) refreshes the native
descriptor catalog across configured workers. A new snapshot is published
only when every worker agrees and the Hand's configured capability gates
are satisfied. An unavailable or inconsistent worker makes discovery fail
closed, retaining the last agreed dispatch snapshot. Schema probes are
read-only: they do not lease projects, clear uncertain-operation fences,
or replay native operations.

`SERVER_MOUNT_PATH` enables transfers. `FILE_UPLOAD_MAX_BYTES` defaults to 8 GiB.
Uploads use bounded base64 chunks over private native REST staging, without
putting file contents in model context. The former Python raw-upload endpoint
is retired; the operator accepted this single transport in #373. The existing external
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
service identities. The external Java engine owns execution within each JVM.
The deployment reuses existing project and control volumes.

Session timeout, autosave and the open project limit share
`project_session_settings.json` in the mounted supervisor directory.
During a legacy cutover, inspect that exact regular JSON file before startup.
The retired bridge could create it as root with mode 0600; the native Hand
runs as UID/GID 1000:1000. With the old writer stopped, verify the existing
settings and transfer only that file's ownership if necessary. Preserve its
contents and restrictive mode; never recursively change volume ownership.
Idle release saves all open programs first and closes only a confirmed
idle, successfully saved project. A failed save or ambiguous operation
does not release worker ownership.

With the supervisor volume configured, Ghidra Settings can change the open
project limit and idle timeout without restarting Java. Autosave also needs
the PostgreSQL scheduler. Older settings
files default to the full configured pool and disabled autosave. A lower
limit affects new opens and creates only. Each open project still requires
one Java process from `GHIDRA_MCP_WORKER_URLS`. The panel offers a confirmed
restart tied to the displayed project and worker state. If either changes,
refresh the list and confirm again. Active and queued work must finish first.

Autosave groups successful edits and explicit save requests by project.
The default quiet period is 5 seconds and can be set from 1 to 3600 seconds.
The Hand batches activity into the PostgreSQL scheduler and uses Valkey for
wakeups. A single-program request must identify exactly one open program by
name or path. The worker saves all open programs together when free.
`queued: true` confirms that PostgreSQL recorded the request. Wait for the
save to finish before assuming the edits are on disk. Repeated requests
extend the quiet period. Check `autosave_status`, `autosave_pending` and
`session_generation` in project session info. A failed or cancelled save
can leave unsaved changes. An old timer cannot restore in-memory edits after
a Java process exits. Disabling autosave drains pending changes, including
edits dispatched under the prior policy, and restores immediate manual
saves. Disabling a worker with an open project first saves pending changes,
even if the project stays open. A failed save prevents disabling the worker.
Managed save and reopen checks remain synchronous.

Editor reads return the current project `session_generation`. Pass it on
guarded edits and keep the returned `autosave.session_generation` even with
autosave disabled. To save that edit use `save_program` with that generation,
the exact program path and its `file_id`. The Hand checks the open file
and generation under the project lease. After a reopen, reload before
editing or saving. An older client can still request an unguarded save by
program alone.

A closed project can be renamed while a different project is processing a
command. Rename still needs an idle worker and rejects conflicting paths
and unresolved worker states.

## Managed jobs

The Rust journal orders managed jobs by admission within conflicting projects.
It allows 128 active jobs and 32 conflicting jobs. Copies reserve both projects.
Scripts share one execution slot. Independent workers progress concurrently.
Managed admission waits up to 120 seconds. Direct calls take only the project
lease (up to 30 seconds) for routing and multi-request context checks. A
managed job reserves its project against unrelated direct requests.

The Java worker owns scheduling of native requests. Deploy the headless
engine with the authenticated /worker/operations protocol before enabling
receipt recovery. Verify GET /worker/operations returns protocol 1 inside the
private network. The older engine continues to support synchronous replies
but cannot confirm missing responses. The router includes a fresh operation
UUID in each native request and records it in the durable worker fence.
One-shot jobs expose native_operation_id and job_status attaches the current
worker receipt when available. The managed job UUID remains separate.
The worker prioritizes save/close over metadata and regular work, with aging.

On transport failure the router reads status by UUID and retrieves a completed
reply. It may cancel an operation still waiting for the worker. A running
operation gets a bounded observation window. Missing or conflicting receipts,
restarted JVMs and expired results leave the outcome unknown. Never reissue a
mutation merely because its HTTP response was lost.

Only accepted, uncancelled behavior
reads with a verified persisted fingerprint can resume after a router restart.
Reopen their project and uniquely selected program within 120 seconds of the
restored job reaching the front of the queue. Running operations are never
replayed. Check the worker and confirm recovery after an unknown outcome.
A journal write failure closes admission to protect durable state. Restore
storage health and restart the router before admitting additional work.

The project queue in the Control Panel uses compact job_list pages. Individual job_cancel
requests are persisted before notification. A retryable pre-dispatch failure
permits a new request with a fresh UUID. Reuse an existing UUID to look up
the original receipt. SigNoz receives job_queue_wait and
job_execute timings without job IDs or program names as labels.

The job journal is required even on loopback with scripts disabled.
Set GHIDRA_WORKER_CONTROL_DIR or GHIDRA_MCP_JOB_ROOT to an existing writable
directory. The service fails before binding its port if it cannot open the journal.
When the supervisor directory is mounted, the job journal is stored in its
`analyzer-jobs` subdirectory. A separate existing directory can be selected
with `GHIDRA_MCP_JOB_ROOT`. One process holds the journal's exclusive lock.
`GHIDRA_MCP_ALLOW_SCRIPTS=true` additionally enables `start_script_job`;
the engine must independently authorize scripts. Direct Java script routes
remain private execution primitives: neither `run_script_inline` nor
`run_ghidra_script` is published as a public MCP tool. All script invocation
passes through managed jobs with durable identity. This is authorized Java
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
item. One-shot records retain up to 2 MiB of UTF-8 output, with original
size/hash and explicit truncation. Project jobs retain up to 6 MiB of structured
checkpoints, or 32 MiB when intermodule linking is enabled. Check
`job_status.output_limit_bytes` for the effective ceiling. Admission reserves
that capacity within the existing 512 MiB total output budget and 256-record
limit. Terminal linked jobs return unused space above the greater of 6 MiB
and their actual retained size. Checkpoints are never silently truncated.
Retention maintenance is explicit; there is no automatic replay or deletion.
A running record from a previous router process becomes `outcome_unknown`,
not succeeded or cancelled. An unconfirmed worker must be recovered explicitly;
startup refuses unknown jobs until recovery is confirmed and separately
verifies the pool is idle.

## Managed cross-project copies (#592; unreleased WIP)

The Ghidra **Hand**, not Analyzer-G, owns the durable UUID journal for
`start_cross_project_copy_job` with exact source and destination project IDs,
source DomainFile path, destination folder/name, and `mode=copy|move`. Native
GZF export and import are bounded and non-overwriting. The owner journals the
workspace artifact hash, import receipt and independently queries both native
project file inventories before it reports its **copy stage** complete.
`move` is intentionally **not** a completed source move: the source is **never
deleted** by this job. An independently verified native content-identity
receipt and a separately authorized deletion operation are still required.
The current native list-file API verifies path, file kind and presence, **not
full equivalence of program bytes/types/annotations**. The result explicitly
reports `content_identity_verified=false`, `source_deletion_performed=false`
and `move_complete=false`; claiming an atomic cross-project move is forbidden.
An interrupted copy keeps both project IDs fenced in the existing journal and
is never replayed automatically; a distinct operator reconciliation contract
must be accepted before such a fence can be released. The staged GZF is
retained for independent inspection and no source project data is removed.

## Project-wide native analysis sweep

With a compatible native catalog and durable job storage, use
`start_project_analysis_job(job_id, project_id, folder, max_programs,
timeout_seconds, recover_direct_calls, export_c, resume_from)` on an
open project with **no open program handles**. The folder defaults to
`/` and includes its descendants. The program limit defaults to 512
(maximum 512); larger inventories are rejected before opening programs.
Timeout (1–1800 seconds, default 300) bounds each analysis/recovery or
decompile request, not the entire project; decompile transport allows
15 extra seconds. Metadata/save/close have separate 60-second bounds.

The job inventories canonical program paths, opens one program at a
time, and runs analysis when its native analyzed flag is false.
Optional `recover_direct_calls=true` is exposed only when the native
descriptor matches. It recovers already-decoded direct-call targets
with bounded passes and overlap checks, before save and reopen. It
does not infer indirect/callback targets or arbitrary pointer values.
Recovery counters distinguish convergence from exhausted bounds.
The managed sweep allows up to eight native recovery rounds per program,
continuing only after a bounded round reports newly created functions.
A no-progress round stops; non-convergence is reported as incomplete.

Optional `recover_functions=true` selects the extended compatible
engine contract: decoded direct calls, unique existing computed-call
references, defined function-pointer data and registered entry points.
It also accepts constant native stores to defined writable function-pointer
slots, with no arbitrary register/value guessing. On native x86, an
existing concrete entry witness can seed the stock disassembler within
a maximum 4 KiB undefined executable region. An unverified decoded
body rolls back the native transaction, and existing defined data is
never cleared. Created and newly decoded entry counts are confirmed
only after saved readback. It never invents cross-program call XREFs;
created entries are individually verified after save/reopen. `program_paths` optionally selects an exact subset
of the folder inventory; `reanalyze=true` explicitly reruns analysis.

After a confirmed successful native relation job,
`get_firmware_dependency_closure(project_id, job_id, roots)` traverses
the saved directed dependencies for selected root program paths. Both
native source receipts and historical pair checkpoints remain readable.
It separates explicit native import reachability from conditional typed
producer-consumer reachability. Shared GUIDs and DEPEX/ordering candidates
are not traversed as mandatory dependencies. The returned paths can also
be used directly by the next `start_project_analysis_job`: pass
`dependency_job_id` (confirmed source relation job UUID) together with
`dependency_roots` (exact program paths). The Hand resolves the selected
closure **before any worker dispatch**, selects native import edges by default,
and includes conditional typed service edges only when
`include_conditional_dependencies=true` and that source job actually
verified them. It rejects incomplete or discarded source journals, another
project, absent roots, duplicate or out-of-folder targets, program-count
overflow and any simultaneous explicit `program_paths` or firmware import
selection. No silent truncation or fallback to unrelated modules occurs.

The exact ordered selected paths, source scope digest, source journal digest
and roots are saved in the durable job record before execution. An identical
UUID retry reads this snapshot even if the source journal is later discarded.
A new resume job with the same selector uses the *prior job's frozen
selection*, not a newly computed graph, and existing inventory/artifact
identity checks still gate C reuse. Changing the roots, source UUID or
conditional-edge choice for a resumed job is rejected. For a different
scope, submit a **new** job without resume. A job holding a previously
computed dependency selection is not evidence that the underlying program
relations are still current. No additional graph database or native program
mutation is involved.

For a managed firmware sweep, supply `firmware_workspace_path` and
`firmware_sha256` together. The Hand enables supported UEFI entry typing,
table propagation, GUID discovery, GUID linking and static service linking
when omitted. This also covers a verified `firmware_existing_folder`.
A folder name, extension, project name or list of paths never opts in.
Set `link_guid_candidates=false` to skip both link stages, or set only
`link_service_evidence=false` to retain GUID linking. Explicit contradictory
options are rejected. C export, forced reanalysis and mapping repair remain
opt-in. A retry of the same job UUID uses its stored plan for omitted stages.
Inspect `project_spec` for the effective choices and `guid_candidate_summary`
for graph completeness. Unsupported stages are not enabled automatically.

For managed firmware, the Hand validates native first-analysis receipts
against the exact open module before reusing them. Engines without inline
receipts run the dedicated operations. Recovery can add references, so a
requested recovery pass still triggers fresh GUID discovery. Saved evidence
is rechecked after reopen in either case.

With `link_guid_candidates=true`, the sweep first verifies every
selected program, indexes defined EFI_GUID values, and then persists
scoped candidate matches in native Program property maps before C
export. It verifies source and target provenance, saves and reads back
the graph digest, and refreshes
previous pairs that no longer match. Choose the scope for a single
firmware version; native imported-program relations exclude distinct
container identities. Bounds or incomplete evidence prevent a complete
candidate-pass result. The headless Ghidra MCP owner builds the
directed plan for up to 512 programs, checks previous targets and keeps
a temporary cache of evidence. Its worker pool compares targets in parallel.
The owner saves each source once and reopens it to verify every map digest.
Cancellation takes effect between sources. A single-use cursor expires
after 15 idle minutes. A failed write is never replayed automatically.

The Hand passes the selected scope and verified service evidence digests
to `/run_firmware_relations`. Engines without this contract do not advertise
managed linking. Each `firmware_source_verified` checkpoint retains one
source digest and ordered triples of target index, import count and service
count (-1 for unavailable evidence). Indices use lexicographically sorted
scope paths. Native Program maps retain the full evidence. The graph has
no cumulative relation-count cutoff. The journal byte ceiling still protects
the connector's memory. `link_batches` and `link_workers_peak` report
verified native groups and peak configured group width.

Running linked jobs append NDJSON under the exclusive journal lock. Keep
the active `.job-events-<uuid>.tmp` file with its JSON header. On restart
the owner checks the committed byte count and SHA-256, ignores any
uncommitted tail and fences interrupted work. Terminal records contain
the entire journal in a single JSON file again.

Explicit native library path bindings to unique registered exports are
recorded separately. With `link_service_evidence=true` (requires the
GUID pass and compatible native contracts), a bounded native decompiler
pass persists typed static UEFI service calls and verifies their digests.
It links consumer and producer observations with matching family and
GUID in independent native maps. FFS ordering requirements and DEPEX
predicate/producer candidates are separate records, restricted to the same
verified container. Complete postfix predicates are retained, including
NOT/OR and SOR; a candidate is not a mandatory or satisfied dependency.
Canonical, statically addressed InstallPpi descriptor lists must terminate
within the native bound; each descriptor is a separate observation, including
null-interface marker PPIs. A referenced pointer-data run preserves native
DATA references to existing function entries as same-address-space RVAs.
Overlapping runs may contain adjacent data: neither their extent nor target ABI
is asserted. Exact public PCD/PI PCD archive declarations are recorded
separately where the observed slots support the layout.
The restricted static interface pass records exact typed table slots and
native method signatures, and a same-block LocatePpi/LocateProtocol
output-to-computed-call trace. Compatible signatures yield conditional
method candidates, not unique runtime targets or CALL XREFs.
Saved maps are historical until explicit fresh native revalidation of both
programs with the matching scope. An incomplete semantic stage is reported;
independent verified observations can still be persisted.

Project jobs return terminal `partial` for incomplete semantic recovery after
module verification. Check the stage counters and journal for affected programs.
Typing, table, GUID and service evidence warnings can return
`analysis_outcome=completed_with_warnings`. A service-only warning also permits
read-only traversal when verified link receipts cover the entire inventory.
`manual_review` shows up to 64 recorded items with reasons, addresses
when available and the count of omitted objects. Older jobs can have fewer
examples. A retained, intact journal with complete relation receipts allows reading
verified relationships with `read_only_partial_graph=true`. These results
cannot select a new job or prove that missing dependencies are absent.
New jobs with confirmed per-function export failures return `partial` when at
least one function succeeded, every module was verified and every requested
function was attempted with a definite outcome. A total export failure stays
`failed`. Retained legacy states stay unchanged. `analysis_outcome=incomplete_c_export`
identifies missing C output. Inspect the module artifact from `manual_review`
for failed addresses. Strict export coverage remains false.
Read-only traversal still requires the retained digest, full-scope source
proofs and matching counts. This graph cannot select another job.
Incomplete GUID inventory still permits later
independent scans, but never publishes a partial cross-program link plan.
Failed writes, lost verification, cancellation and uncertain outcomes retain
their distinct existing states.

For saved, already analyzed programs, submit the same folder or selected
inventory with `refresh_scope_sha256` from the review, explicit
`refresh_link_paths`, `link_guid_candidates=true` and optionally
`link_service_evidence=true`. This checks the full ordered path digest,
reindexes evidence and processes only pairs touching a listed endpoint in
either direction, including prior links. The result has
`link_scope=incident_pairs_only` and cannot serve as a full dependency graph.
Use a new job ID and omit import, analysis overrides, recovery and C export.


The job explicitly saves changed analysis, closes, reopens and checks
the flag and function count. It never closes pre-existing caller
handles. A failed save or unverified release stops the sweep and
preserves the handle. Confirmed open failures without remaining
handles are reported and independent programs continue. Confirmed local
analysis/recovery rejection after opening a program can continue only
after exact handle ownership, idle state, explicit save, reopen and
matching analyzed flag/function count have been verified; the journal
records incomplete analysis and the preserved state. Read-only
programs are skipped and non-program files counted separately.
A timeout or non-object response fences the worker; no replay.

With `export_c=true` and configured Server workspace, the job inventories
functions by exact native address and writes each program's C output to
an immutable NDJSON artifact under `analysis-results/<job UUID>/`.
The manifest includes source SHA-256, DomainFile identity, mapping,
engine build, inventory digest, size, SHA-256 and per-function outcome.
External functions without local bodies are counted separately. Unknown
count discrepancies or failed/unattempted functions prevent full
coverage. Each program is limited to 100,000 listed functions and 256 MiB
(or the configured transfer limit, if lower); a job has a 2 GiB total
artifact budget. These are outputs, not another analysis database.
Every published artifact is read back before its checkpoint is accepted.
A complete export additionally verifies every C row, unique native address,
function inventory digest, header identity and exact summary on the same
confined file descriptor. `readback_verified=true` confirms this readback;
for incomplete artifacts it confirms bytes only, not complete coverage.
The same complete-row validation is required before reusing a full export.

With managed jobs and workspace transfers configured,
`verify_project_analysis_job(project_id, job_id)` independently rechecks a
confirmed terminal C-export job without allocating a worker or changing the
native project. It checks the retained journal digest, selected inventory,
firmware source bindings (when requested), each complete artifact's identity,
counts, digest and actual C rows, and every requested stage's checkpoint.
`complete_requested_scope=true` requires all of those checks, including
complete C coverage; missing or changed artifacts produce explicit bounded
problem samples. Failed or incomplete jobs never become successful by this
readback. This is historical checkpoint evidence: it does not certify
current native program state, arbitrary runtime calls or complete flash
traversal. The report contains no C source; the existing artifact store
remains authoritative. A discarded or unconfirmed journal cannot be verified.

`job_status` exposes project_progress; `job_read` reads append-only
NDJSON inventory, per-program and summary checkpoints. Cancellation is
cooperative at inventory/program/function boundaries, not a JVM
interrupt. Identical UUID retries return the existing job. With a
new UUID and `resume_from` referencing a confirmed terminal C-export
job of the same project and scope, matching completed exports are
reused only after verifying program identity, function inventory and
artifact SHA-256. Missing or modified outputs are regenerated;
changed scope is rejected. Incomplete C artifacts can reuse successful individual rows only when
the prior program identity, function inventory, and complete artifact
digest match. Each reused row is read from the same descriptor and
checked again by its digest; failed or missing rows are regenerated.
Unknown native responses retain the preceding confirmed C rows, with
unknown and unattempted counts distinguished. Such a checkpoint is
eligible only after explicit recovery confirms termination. After each function row, sync the artifact prefix and commit its size
and SHA-256 to the existing job journal before dispatching another
request. After a process loss, only the journal-confirmed prefix is
eligible for reuse, and only after native termination is confirmed.
Ignore uncommitted trailing bytes. The retained .partial path remains
recoverable even if final publication has not completed.
An uncertain job is never automatically resumed or replayed.

A verified native analyzed flag is **not** proof of complete analysis.
This stage does not yet resolve arbitrary runtime interface assignments,
complete DEPEX dispatch closure or actual cross-module method-slot targets
(#574, #572, #576). Native GUID candidates are a separate evidence category.
Production firmware acceptance remains separate.

## Phase-specific UEFI entry typing

When the native schema supports it, set `apply_uefi_types=true` on
`start_project_analysis_job`. This is opt-in and uses the existing
managed project lease; the underlying mutation endpoint is not exposed
as a public standalone tool. After initial native analysis and before
function recovery, the engine verifies native FFS provenance, exact
saved path and source digest, PE/TE header, registered executable entry,
language and compiler spec. For IA32/X64 PEIM, PEI Core, DXE Core,
DXE drivers, EFI applications and traditional/combined MM drivers,
it resolves the appropriate pinned EDK II archive definitions into the
program's own datatype manager and checks pointer widths, critical
structure sizes/offsets and entry prototype. PEI/DXE core prototypes
are distinct from EFI_IMAGE_ENTRY_POINT; traditional/combined MM uses
the EFI image prototype during initialization (PI 1.9, volumes I, II
and IV). IA32 uses __cdecl
and X64 uses the native Windows __fastcall model. Archive-local pointer
width is not treated as the resolved program ABI.

An existing compatible signature is reused. A protected or nontrivial
incompatible signature, ambiguous/unsupported FFS phase or contradictory
provenance is unresolved; existing labels, comments and instructions are
not cleared. Conflicting datatype resolution is transactional and does
not replace user types. Save/reopen checks the same signature evidence
digest before reporting verification. The job reports separate
uefi_typing_verified, uefi_typing_changed and uefi_typing_incomplete
counters; an incomplete requested stage prevents overall success and
is reported separately from independent candidate evidence. Unknown native outcomes fence the worker.

This stage verifies the entry ABI and selected native type layouts,
not all service-call ABIs or full UEFI type propagation. SEC,
unsupported MM foundation/standalone modules and ambiguous combined
PEI/DXE entry points remain unresolved without additional evidence.
With the additional opt-in `discover_uefi_guids=true`, after function
recovery the job examines known GUID bytes at existing native data
reference destinations in initialized memory, including embedded data in
executable sections only when it does not overlap decoded instructions,
function bodies, defined data, or native entry/flow targets. It uses
the installed firmware-utils GUID database and a verified EFI_GUID
type. It does not scan all bytes, clear existing data/instructions,
rename symbols, or infer a service call. Protected or overlapping data
remains unchanged and is counted as blocked. An exhausted scan budget
produces no edits; unresolved or blocked scope prevents a successful
requested stage. The job compares the evidence and database digests
and candidate counts after save/reopen, including partial results.
Counts cover only this bounded candidate scope, not all GUIDs in a
firmware image. With `propagate_uefi_tables=true`, the pass additionally
uses native SSA and verified entry parameter storage to type previously
undefined writable globals holding PEI/system/boot/runtime table pointers.
For verified IA32 PEI, this also recognizes restricted leaf PEI Services
accessors using native instruction dataflow, and refines only eligible
return signatures. Counts and readback digests include both categories.
Only exact pointer-width loads and native write references are accepted.
Conflicting data or multiple known writes block the candidate. A bounded
scan with no eligible candidates is not proof of full propagation.
Readback checks the persisted evidence digest. Neither pass asserts
runtime interface assignment or arbitrary dynamic call resolution.

## Native firmware inventory and individual module import

With matching native headless descriptors and workspace staging enabled,
`inventory_workspace_firmware(project_id, workspace_path)` returns the
source SHA-256, native IFD region and FV/FFS ancestry, section SHA-256 values and parsed
DEPEX dispatch expressions. Unknown/malformed expressions are explicit.
A native IFD at the start of the image is inventoried with checked
non-overlapping region bounds, and the primary BIOS region is opened as
native FV. Region SHA-256 values and other section counts are retained.
Other flash regions are not executable module imports.
Native traversal success does not imply full flash coverage: `corpus_complete`
is false because the native filesystem may skip unsupported/malformed content.
Input is limited to 256 MiB, sections to 128 MiB, enumerated section bytes
to 512 MiB, rows to 4,096 and inventory output to 4 MiB. The native scan has a
cooperative 90-second deadline; native filesystem mounting is not a hard
memory/time isolation boundary.

`import_workspace_firmware_section(project_id, workspace_path,
container_sha256, section_path, section_sha256)` imports one exact executable
section from that inventory. A different workspace digest is rejected before
staging. It requires an open project without program handles; the native PE/TE
loader is selected explicitly, with no raw fallback or overwrite. The program
path is derived from the full container SHA-256 and native section path digest.
Native Program options persist the provenance and the owning FFS file's DEPEX
expressions. The module display name is the native FFS name or GUID;
its immutable domain path remains version-scoped. Reuse requires matching stored provenance and section digest;
save/reopen checks exact identity. PE and TE imports do not automatically load or link other libraries.
A worker retains at most one immutable source-path/digest-bound native
inventory snapshot, cleared on successful stage cancellation. It retains
no mounted filesystem or program handle. Each import still mounts the
native filesystem and verifies the current container and selected section
bytes, including when reusing an existing saved module.

When advertised by the catalog, supply both `firmware_workspace_path`
and `firmware_sha256` to `start_project_analysis_job`. Do not supply an
independent folder or program_paths selection: the job derives its exact
scope from the verified executable sections of this one source.
Under one exclusive project lease it stages the source once, verifies
the full native inventory and program-count limit before imports, and
journals the planned module identities and each confirmed import.
Confirmed module failures are counted separately and do not prevent
independent imports or analysis, provided no program handles remain.
A failed import prevents a successful overall result or complete GUID
candidate pass. Uncertain native requests retain the stage and fence
the worker; never automatically replay them. Cancellation stops between
confirmed operations and does not undo saved modules. Confirmed cleanup
precedes the scoped analysis. The reopened program's source SHA-256,
DomainFile ID and language must match the import before analysis, after
save/reopen and after relation linking. An identity mismatch preserves
the open program for inspection. Identical UUID submission is a lookup;
a new UUID revalidates the source and native saved provenance before
reusing imports. C-export resume additionally requires an identical
verified program scope. A new job without export resume can recheck
imports after a previously confirmed partial failure.

For an existing annotated firmware project, additionally specify the advertised
`firmware_existing_folder` with the exact existing folder. The source path
and SHA-256 are still mandatory; this replaces import, not the existing
managed job/lease. Native preflight requires a bijective match of all source
executable sections and the saved programs under that folder, no read-only
or versioned programs, and exact original native FileBytes digests. It rejects
duplicate/ambiguous hashes, mismatched provenance or a different program
identity before modifying any program. Each bound program retains its original
DomainFile ID, path, name, functions, types and annotations. Save/reopen
verifies provenance; a repeated binding performs no new write. The two
private native endpoints are not public standalone mutation tools.
An existing program whose native mapping has no initialized executable
memory can still have verified source provenance. The job reports it as
`no_initialized_executable_mapping`, increments the explicit mapping-unavailable
and skipped counters, and continues independent programs without claiming
complete native analysis. This does not establish that the source is data-only.

When the native binding descriptor advertises `repair_compact_pe_mappings`,
explicitly set it to `true` together with `firmware_existing_folder` to
request recovery of eligible missing compact PE32 mappings. Default binding
remains provenance-only. The engine requires an exact single-section IA32
PE at its preferred base, verified original FileBytes, bounded compact raw
offset and matching existing uninitialized native block. Data directories,
relocations, modified source bytes or protected code/data are rejected. The
existing block is initialized in place with a verified copy of source bytes;
this does not claim a file-backed sub-block. A saved repair record and block
bytes are verified after reopen; the old analyzed flag is invalidated so the
managed sweep analyzes the repaired program. No new import or program rename.
`firmware_mapping_repaired` counts verified repairs separately from missing
mappings, which remain incomplete with a diagnostic reason. Repeated jobs
with a fresh preflight do not repeat a repair.

A successful job only verifies the selected native scope, not full
firmware coverage. Nested/compressed corpus acceptance, complete dispatch
closure, other entry phases, arbitrary dynamic interface resolution and
corpus-scale acceptance are not established by this bounded workflow. The native filesystem still mounts the container
per module, so improved enumeration reuse is not proof of scalability.


## Manual cross-program navigation and semantic relations

The Java owner exposes the native external library association and reference
managers. With matching engine descriptors, the existing Ghidra Hand and
Analyzer-G project routing forward these operations without a second database:

- `get_external_library_bindings` reads associations.
  `set_external_library_binding` selects two exact open program paths;
  `expected_path` protects a prior association (omit for unbound).
  `clear=true` removes only the selected association.
- `add_external_reference` creates a USER_DEFINED native external reference
  to a mapped target address in the selected associated program. Existing
  operand references are not replaced. `get_external_references` exposes
  the native external-space address, target program/address and provenance;
  `remove_external_reference` deletes the exact user reference/operand.
  Explicit links are not runtime observations.
- `get_semantic_relations`, `set_semantic_relation` and
  `remove_semantic_relation` manage manual relation records in the source
  Program's native property map, separately from generated evidence.
  Select an exact target path, stable `relation_id`, native source and
  target addresses; use the current `relation_sha256` for updates/removal.
  Omit the expected digest only for creation. Manual labels and notes
  neither alter instructions nor manufacture a CALL XREF.
- `remove_firmware_relation` removes exactly one saved automatic observation
  using the current pair digest and zero-based indices into the read
  response's `records` and its `relations` array. The automatic evidence
  remains unchanged; a subsequent native recomputation may restore the
  observation. Historical job checkpoints are not rewritten.

Save and reopen the affected source program to verify persistence. The
automatic relation digest and explicit manual provenance are distinct.
Historical manual records provide navigation identity but do not claim
current target verification.

Native `analysis_status` distinguishes running, native-analyzed,
not-marked-analyzed and unknown; an unavailable native flag is not false.
It does not claim semantic completeness or infer unobserved analyzer
passes. Partial, interrupted and resumed managed work is accounted for
by the durable job and per-program checkpoints.

## Stored scripts and job retention

Ghidra Hand reads stored Java source from the existing Server workspace:
`analysis-scripts/<project_id>/<script_name>.java`. Upload or edit these
files through the existing Server file tools. `list_scripts(project_id)`
lists candidates in that project's directory; `read_analysis_script`
returns the source and SHA-256 for review. Directory and file symlinks are
rejected. To migrate a reviewed source explicitly, stage the exact file under
`analysis-script-imports/<project_id>/<script_name>.java`, then call
`install_analysis_script(project_id, script_name, source_sha256)`. This
copies the bytes with hash verification, no overwrite, idempotent readback
and no execution. It does not accept a path into another project's source
directory. Existing source-only workspace copies remain supported.
`start_stored_script_job` requires the reviewed SHA-256 and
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
replayed. The default journal allows 256 non-discarded records within a 512 MiB
reserved output budget and 16,384 total identities. The Ghidra Hand owns
persistent `job_capacity.json` in its existing locked `analyzer-jobs` journal
directory. Read it with `job_capacity_settings` and change it through
`set_job_capacity(retained_record_limit, identity_limit,
retained_output_budget_limit_bytes)` or the Control Panel Ghidra worker view.
`retained_record_limit=null` disables the record-count ceiling **only**;
identity and byte-budget ceilings remain enforced. Lowering a limit never
removes existing records, but may block new admissions until explicit output
retention maintenance. No automatic deletion or UUID reuse occurs. Archive
needed results before discarding them. The 16,384-identity maximum protects
journal reopening; no setting authorizes discarding historical identities.
Settings survive worker restarts and do not require a Control Panel connection
for normal MCP execution.

## Worker recovery and shutdown

The persistent supervisor directory also holds an exclusive lock and a
durable pending-operation record per worker. The HTTP transport records
dispatch before sending the request and clears the marker only after a
complete response from the expected generation. A timeout, dropped future,
unexpected generation or interrupted supervisor command does not release
the marker. The recorded origin must match the configured worker order.

An unassigned idle worker can reconcile a changed native PID on demand
during inventory or before project allocation. The fixed read-only probes
verify no open native project, the configured storage root, and a valid
inventory while the supervisor PID stays unchanged (five-second total
probe budget). A failed or cancelled idle probe is retried on a later
request; no supervisor restart, pending marker clearance or operation
replay is performed. Active assignments, unknown sessions, unresolved
durable operations and pending supervisor commands still require explicit
recovery. No background health polling is introduced.

On SIGTERM or Ctrl+C the router stops accepting new jobs and asks project
analysis to stop at the next checkpoint. Other managed jobs continue without
a cancellation request. The 165-second shutdown budget starts at the
signal. HTTP gets up to 15 seconds to drain. Discovery stops in parallel
with in-flight scheduled saves, idle release and a managed job drain of
up to 90 seconds. The router reserves the last 65 seconds for saving and
closing confirmed unleased sessions. A timeout does not
confirm native termination. Busy or uncertain sessions remain protected.
Compose allows three minutes for the entire shutdown. A forced stop can
still require recovery.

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
confirmed remains blocked for operator inspection. A pending operation with
a recorded project ID reserves that project across Hand restarts. Other
healthy workers can serve unrelated projects. Legacy markers without IDs
remain quarantined. No existing session is adopted by project name alone.
Manual restarts of active workers require a successful save receipt.
Other project sessions remain accessible while the target saves and restarts.
If the supervisor FIFO has no reader, the Hand rejects the request before
recording a restart. Restore the supervisor and retry with fresh worker state.
If a recorded restart outlives the Hand, the same restart request checks
the original PID and the replacement worker's idle state without dispatching
a second command.
Do not delete lock files or clear pending operations to force a reopen.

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

## Invocation audit ownership (#594)

Ghidra Hand no longer sends public MCP invocation audit events to Control
Panel API via a Hand-level publisher. Gateway, the sole public ingress,
records caller identity, selected Hand, tool result and stream termination
in its own durable journal, independently of Control Panel availability.
Native project/job, supervisor, FIFO, worker fence and C-export evidence
remain the authoritative Ghidra journals and are not represented as a
confirmed job completion merely because a Gateway MCP call returned HTTP 200.
The Hand keeps direct OTLP metrics/spans/diagnostics and does not acquire a
new Gateway or Panel dependency for the internal engine operations. Cut over
only after the Gateway journal and protected administrative reader are
available on the deployed node; preserve historical Panel call records.

The old HandCore audit publisher module has been removed from the common
source; Ghidra keeps its own native jobs, worker fencing and direct OTLP export.
