# Briareus V1 / Analyzer-G

### Targeted call-site review

Incoming action links, route maps and full graphs can include `unresolved_calls`.
Each item identifies a call site and target with no known owning function.
These references are separate from confirmed edges. Check `edges_truncated`
and `unresolved_calls_truncated` independently. For a module-wide review use
`analysis_graph` with `operation=get_full_link_map` (native `get_full_call_graph`),
`format=unresolved_calls` and a `limit` from 1 to 1000.
Pass back `next_cursor` as `cursor` on the same unchanged program until
`complete=true`, including after an empty page. Restart if the cursor is
rejected. Only executable reference sources without an owning function are
covered. Unrecognized instructions without references remain outside this scan.
An action listing uses actual body ranges. `inspect_low_level_region` can
disassemble bytes and requires native write policy.

Use `get_help` for `action_quality_write` / `recover_call_site` on a supporting
engine. Supply the program, `call_site` and the independently identified
`caller_entry`. Start with `dry_run=true`. An optional `repair_start` must be
the first undefined byte reached by fall-through from that caller. A preview
of a realignment reports `requires_redecode` with unverified reachability.
Use `dry_run=false` only after review. Read the links again and explicitly save
the program after checking the result. No folder job or firmware import is needed.


Native Rust semantic MCP decorator over the independently deployed
[Ghidra Hand](../ghidra/README.md). Analyzer-G does not connect to Java
workers, manage projects, own file transfer or job execution, or mount
Ghidra storage. Its existing service identity and public MCP route remain
`analysis-g` and `/analysis-g/mcp`.

- `backend.rs`: bounded MCP transport to the actual Ghidra Hand endpoint
  selected by `GHIDRA_MCP_URL` (default
  `http://ghidra-mcp-hand:8000/mcp`). No automatic replay of native calls.
- `operations.rs` and `native-operations.txt`: 253 reviewed native Ghidra
  capabilities are **private inventory**, never a publishing allowlist.
  `families.rs` and `public-families.txt` own the explicit mapped native
  routes and smaller typed public semantic family registry, including
  Ghidra-owned project transfer paths. Other routes
  are deliberately specialized, retired, or internal-only. New native
  descriptors are **never** automatically published.
- `catalog.rs`, `query.rs`, `references.rs`, `analysis_job.rs`,
  `annotations.rs`, `hashes.rs`, `scripts.rs` and `vocabulary.rs`: closed-enum typed public operations, native routing,
  command/standard projections and full native job-option translation.
  Code, paths, data, symbols and retained job output are not rewritten.
- `settings.rs`: owner-persisted vocabulary selection in the
  `analysis_g` PostgreSQL schema, with an authenticated private management
  endpoint. Control Panel is an optional administration client, not a runtime
  dependency.
- `mcp.rs`: public forwarding, caller-facing result/error projection,
  native telemetry; Gateway owns public MCP invocation audit, not this Hand.
- `runtime.rs`: resource composition, upstream catalog readiness, private
  HTTP router, discovery registration and graceful telemetry/backend shutdown.
- `main.rs` and `config.rs`: independent Hand identity, environment and
  telemetry settings, private listener address and application entrypoint.

Ghidra Hand exposes native names through its ordinary `/mcp`.
Analyzer-G publishes a typed `query_actions` (command mode) or
`query_functions` (standard mode) for bounded function listing, filtering,
pagination and counts, replacing native list/count/search variants. Function
call links and address references remain separate read families,
`query_action_links|query_function_calls` and `query_references`,
with explicit direction, program and project. `action_behavior` (standard: `function_behavior`), `project_read`,
`project_session`, `program_read`, `type_read`, `type_edit`, `job_query`
and other explicit read/write families contain closed `operation` enums.
Their published schemas merge only the recognized fields; the exact
variant's schema is returned by
`diagnostics(topic="help",subject="action_behavior",operation="get_high_level_behavior_view")`.
Every call is validated against that original variant schema before native
forwarding. A native operation is not public merely because it appears in the
known inventory. Unknown or deprecated public names are rejected.

The Ghidra-owned `project_transfer_copy` family handles bounded copy stages; `move` does not automatically delete the source.
The Ghidra Hand's own native MCP remains independent. Ghidra continues to own project lifecycle,
transfers, workers, durable jobs and native authorization. The project-wide
sweep preserves its native options under `scope/stages/output/resume`
without introducing a second journal in Analyzer-G.

For a managed firmware sweep, pass `scope.firmware_workspace_path` and
`scope.firmware_sha256` together in `start_project_analysis_job`. Omit
`stages` to let the Ghidra Hand select supported UEFI typing, tables,
GUID discovery and static intermodule linking before optional C export.
The same applies when binding `scope.firmware_existing_folder` to that source.
Ordinary project, folder and program selections keep opt-in stages.
Use `stages.link_guid_candidates=false` to skip both link stages, or
`stages.link_service_evidence=false` for GUID candidates only. Check
`job_query` with `job_status` for the recorded `project_spec` and progress.

A persisted `command` vocabulary is the default; an authorized owner
setting may select `standard`. Exactly one public namespace is advertised
at a time. The owner-managed selected vocabulary survives restarts in
PostgreSQL and does not rely on Control Panel availability.
`annotate_action` (`annotate_function` in standard mode) takes an
explicit project, program and exact native function name, semantic name,
description, confidence and evidence reference. Hypothesis and strong
hypothesis use readable **suffixes** `__GUESS` and
`__LIKELY` at the **end** of the native Ghidra function name
(e.g. `parse_pe_header__LIKELY`), plus a versioned hex-serialized envelope in
that function's native comment. Reads through `read_action_evidence`
(`read_function_evidence`) decode those fields without another database;
unknown or conflicting suffixes remain unclassified. Before writing, Ghidra
checks the exact prior native name and comment inside the native transaction
and verifies both fields by readback. A failure or
ambiguous result is **never replayed**. Existing external comments require
explicit opt-in before replacement.

The highest level `traced` uses `__TRACED` and requires
`"evidence":{"kind":"runtime_trace","reference":"/Traces/boot#42"}`.
Use an existing, closed Ghidra Debugger recording from a trusted source in
the same project. The engine verifies the event thread, snapshot, program
mapping, function and instruction bytes. Ghidra stores the proof in
the native comment and checks again on readback and later reads. Missing or
changed evidence leaves the name unclassified. A saved event establishes
one observed point. Recorder authenticity and the whole description remain
the analyst's responsibility.

For completed firmware jobs inspect `analysis_outcome` and `manual_review`.
After reviewing a module, use the saved folder and scope digest from
`manual_review` in `scope.folder` and `scope.refresh_scope_sha256`, and list
the changed full paths in `scope.refresh_link_paths`. Enable
`stages.link_guid_candidates` and, for service links, `stages.link_service_evidence`.
Use a new job ID. Leave import, recovery, reanalysis and export disabled.
Only incoming and outgoing pairs touching the changed modules are updated.

### Project statistics and batch annotations

Ghidra Hand publishes `project_statistics`, `batch_annotate_functions`,
`read_function_evidence` and `annotate_function`. Analyzer-G forwards
their input and output unchanged. Command vocabulary renames the last three
to `batch_annotate_actions`, `read_action_evidence` and `annotate_action`.
Capabilities are available after the worker and Hand catalogs refresh.

See the [Ghidra implementation notes](../ghidra/README.md#semantic-annotations-and-coverage)
and [public field guide](../../../docs/hands/analysis/analyzer-g.md#project-statistics-and-batch-annotations)
for scope, counts and retry semantics.

### High-value native analysis without tool proliferation

`action_behavior` exposes native C-like pseudocode (single function or at
most 64 names/addresses), disassembly and cache refresh; it does not
reconstruct the original C source. The separate `action_emulation`
(`function_emulation` in standard mode) exposes **isolated** native
P-code emulation and API-hash candidate matching. Hash candidate batches
are bounded by their real native maximum of 10,000 entries and input size.
Native `get_function_pcode` appears as command-mode `get_action_ir` under
`action_read`. `analysis_graph` exposes bounded static call/control graph and
P-code producer/consumer flow, while `query_action_links` and
`query_references` keep function calls distinct from address xrefs. Native
function hashes, similarity searches and evidenced recovery remain explicitly
classified as heuristic/read-only versus native mutating operations. The
semantic registry rejects unlimited full call graphs, excessive depth,
unbounded C-decompile batches and excessive emulator input/steps before
native dispatch, without creating a new public tool for each check.

Ghidra's `analyze_dataflow` is a **static** P-code walk; its
`emulate_function` is isolated P-code simulation. Neither certifies a real
running-program trace or allows automatically writing the
`__TRACED` evidence suffix. Live trace capture is unavailable.

The private `GET|PUT /internal/analysis-g/v1/vocabulary` API requires
`BRIAREUS_SERVICE_TOKEN`; writes replace the selected vocabulary without a revision precondition.
Production uses the existing node PostgreSQL service, with
`ANALYZER_G_SETTINGS_BACKEND=postgresql` and owner-managed
`analysis_g` schema. On startup the owner transactionally upgrades schema
version 1 to 2, removing the obsolete vocabulary revision column. The legacy
`analysis_g.guidance` and `analysis_g.guidance_audit` tables are retired only after copying
owner-scoped entries and audit events in the same transaction. Existing shared
entries take precedence. The universal `briareus-guidance` repository now owns
`agent_guidance` and `agent_guidance_events` in each Hand-owned schema.
New installations create version 2 directly. This is a breaking schema/API
change: deploy the Analyzer-G Hand and its Control Panel API/UI consumers as
one coordinated release; an older Hand cannot safely run against the migrated
schema. The explicit local fixture mode is unavailable in production; no
silent database fallback or privileged Java change occurs.

### Help in ChatGPT and other MCP clients

Call `get_help({})` before using Analyzer-G. This ordinary read-only
MCP tool returns the bundled [agent guide](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/analysis-g/src/guidance/SKILL.md) and enabled
personal defaults. It works even when a client does not display inline skills.
Server instructions recommend this call. Clients decide whether to make it.
The static guide is also available via `resources/read` at
`skill://analyzer-g/SKILL.md`.

Use `get_help({"tool":"project_session"})` for the currently published variants,
then `get_help({"tool":"project_session","operation":"close_project"})` for
the exact input schema, description, owner and effect. Lookups use the same
public catalog and vocabulary as legacy `diagnostics` help. A lookup can
refresh the inventory and never dispatches the operation being described.

### Personal guidance

In Control Panel, open Analyzer-G → Instructions. Help edits the Hand-wide
prompt. Tool help and Hints use the published catalog and allow selection of
a tool and its operations. Base entries are shared. Personal entries belong
to the signed-in user. Saved entries for missing targets remain available
for explicit removal. Only authenticated Panel requests can change these
profiles. The bundled guide and tool schemas remain read-only.

For example, select `firmware_read` and `get_firmware_guid_relations` and add a
hint asking for the source of each relationship. When looking up that operation,
`get_help` and legacy `diagnostics` help return enabled entries in order from
general preferences to tool and operation preferences. The storage keys use
stable operation IDs. Guidance grants no permissions. Never include secrets.

Saving replaces the selected list without a revision precondition. The latest
completed write wins; concurrent editors must coordinate to avoid overwriting
one another. Each selection allows eight
entries with 96 bytes per name, 4096 bytes per body and 8192 bytes of combined
text.

Analyzer-G persists personal preferences and a metadata-only change journal
in its PostgreSQL schema. Gateway and Analyzer-G must use the same environment
and service token. The Control Panel API authenticates to the private settings
route with the service token and derives the owner from the signed-in session.
Without a verified caller only the static guide and catalog are available.
Public schemas, resources and server instructions never contain personal text.
Refresh the client's tool inventory after deployment.

Read-only catalog and capability inspection is exposed through
`diagnostics(topic, subject?, operation?, project_id?, limit?)`. Arguments
are topic-specific:

- `capabilities`, `vocabulary`, and `mode`: no extra arguments.
- `help`: an exact published tool or family in `subject`. Omit `operation`
  to list a family's published variants, or supply an exact variant to get
  its input schema and declared effect. Help does not invoke that operation.
- `search`: a bounded query in `subject`, with optional `limit`.
- `check`: comma-separated names in `subject`; this checks publication,
  not permission to invoke.
- `health`, `connection`, `version`, `storage`, and `project_state`:
  an exact `project_id`.

The previous `search_tools`, `check_tools`,
`list_tool_groups`, `load_tool_group` and `get_analysis_vocabulary` public
entries are retired; stale client calls are rejected before native dispatch.
`load_tool_group` was not lazy loading: the catalog is eager. The compact
candidate also stops publishing the old project-scoped `mcp_schema` export.
Family help describes only admitted public inputs and effects; it is not an
export of the native endpoint catalog. The Ghidra
Hand's native catalog remains unchanged. Required project and program selectors
are enforced before forwarding, with no silent current-program fallback.
Direct synchronous script execution is not public: only Ghidra-owned managed
job tools may execute scripts, subject to native authorization. MCP `tools/list`
and the `capabilities`, `help`, `search`, and `check` diagnostics topics
refresh discovery from the current Ghidra Hand; other diagnostics topics do not
refresh the catalog. A rolling deployment may update Analyzer-G before its
upstream; discovery must not retain an earlier schema or replay native
operations. The listener starts while the initial catalog is pending. Transport
failures back off from two seconds to thirty seconds and keep retrying.
Discovery waits for a verified catalog. Invalid or ambiguous catalogs fail
immediately. A failed native tool invocation is never automatically retried.
A connection failure before dispatch returns `ghidra_unavailable` with
`retryable=true`. A lost reply after dispatch returns `outcome_unknown` with
`retryable=false`. Inspect the project or job to reconcile the outcome.
Hints reuse the request catalog. During an outage, telemetry can still label
calls using public names from the last validated catalog.

Analyzer-G propagates a W3C trace parent to Ghidra. Runtime failures produce
correlated error diagnostics at both layers. Selection misses are caller
rejections, with a single warning when Ghidra owns the diagnostic. Only
allowlisted categories enter telemetry.

Build and test each owner independently with frozen Cargo locks and Rust 1.95.0:

```sh
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/analysis-g/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

[Analysis Hands CI](https://github.com/KobaProduction/Briareus/blob/v1/.github/workflows/rust-analyzer.yaml) checks the
owner crates on matching changes to `v1`: format, locked tests, Clippy, build
and owner image build. A green run on a different revision does not validate
this candidate. Even a green run on the candidate does not establish a deployed
catalog or a refreshed client. Compare `tools/list` counts and serialized
schema sizes before and after under the same vocabulary and exposure policy.
Record mock-only checks separately from hosted acceptance.

The two-Hand integration procedure is in [tests/README.md](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/analysis-g/tests/README.md).
For engine inputs, durable state, worker controls and coordinated
ownership cutover see the [Ghidra owner contract](../ghidra/README.md).

## Invocation audit ownership (#594)

Analyzer-G no longer constructs a Hand-level audit publisher or sends
invocation batches to Control Panel API or requires a panel URL for MCP calls. The
Gateway's separately persisted and authenticated public MCP audit is the
source for client request/response history; this facade still emits native
OTLP metrics, spans and diagnostics to its configured collector. The Ghidra
Hand remains the native job/engine owner and preserves its own durable
checkpoints. Deploy this change only after verifying Gateway audit admission,
persistence and administrative readback on the target node. Older Control
Panel MCP Calls history must remain available during the cutover.

The old shared publisher module was removed from HandCore; this Hand
retains direct OTLP telemetry and independent backend communication.
