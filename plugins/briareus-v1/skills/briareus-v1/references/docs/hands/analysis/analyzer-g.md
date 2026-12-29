# Analyzer-G — Briareus project/session and behavior tools

**Owner:** [V1 analysis Hands](../analysis.md), [Analyzer-G service](../../../services/hands/analysis-g/README.md).
This is the **Briareus public facade**, not a direct command guide for its
underlying external engine. Generic reverse-engineering evidence and naming
methodology belongs exclusively to the independent AI Agent Workflow
`reverse-analysis` Skill.

Follow the [integration boundary](../analysis.md#integration-boundary):
accept usable native MCP capabilities, not perfect binary recovery.
Report unresolved native analysis; do not invent recovery algorithms.

## Project and program are separate from worker state

1. Discover the saved project with `list_projects`; identify its stable
   `project_id`. Confirm target bytes, version, mapping and selected program.
   `open_project(project_id)` attaches an isolated project session.
2. Inspect `project_session_info(project_id)` and `list_active_programs(project_id)`
   before modifying analysis. If multiple programs are active, explicitly
   select a `program` on every subsequent operation; omitting it may silently
   target the wrong program.
3. If a saved program is not open, inspect project files and use
   `open_project_program(project_id, path)` for the existing artifact.
   Losing a worker handle is **not** evidence that the saved program is gone.
   Reimport only on actual missing/corrupt persistent program evidence.
4. Inspect the published tools at call time. Use `diagnostics(topic="capabilities")`
   for currently available groups, `diagnostics(topic="help", subject="<tool>")`
   for a specific schema, and `diagnostics(topic="search", subject="<query>")`
   to find operations. `diagnostics(topic="check", subject="tool1,tool2")`
   checks current publication, not permissions. The old `list_tool_groups`,
   `load_tool_group`, `search_tools`, `check_tools` and
   `get_analysis_vocabulary` public entries are retired; refresh the MCP
   client catalog instead of calling an obsolete method. The native Ghidra
   Hand still owns its separate internal catalog.

## Project statistics and batch annotations

Ghidra Hand publishes and executes `project_statistics`, `batch_annotate_functions`,
`annotate_function` and `read_function_evidence`. Analyzer-G projects those
schemas onto the selected vocabulary and forwards requests to Ghidra.
Confidence checks, concurrency control, receipts and coverage share one implementation.

In Control Panel, choose **Ghidra** or **Analyzer-G**, then **Projects**.
Open a saved session, or choose **Statistics** on an active or busy project. Use
the project folder browser to narrow the next calculation. Refresh compares
annotated counts with the last complete snapshot in this view when the
selected files are unchanged. Search the module table by path and switch
between coverage, evidence and symbol counts. The separate documentation
check still applies only to individually opened programs.

The copy summary counts successful incoming and outgoing cross-project
program copy jobs from the retained Ghidra journal. Counts cover the whole
project regardless of folder filters. Repeated copies count separately.
Missing journal data is shown as unavailable. Copy counts do not measure
ported functions, verified source code or deletion of the original program.
The read-only panel endpoint is `GET /admin/api/analysis/projects/{id}/statistics`.
It accepts `tree`, `deduplicate` and newline-separated `exclude` paths.

Call `project_statistics` once for an open project. Programs can remain closed.

```json
{
  "project_id": "ghp_example",
  "tree": "/Firmware",
  "exclude_paths": ["/Firmware/OlderBuild"],
  "reference_paths": ["/Firmware/Reference"],
  "deduplicate": true
}
```

By default the tree is `/`. Optional `paths` restricts the selection to exact
absolute program paths inside the tree. Each list accepts up to 4096 paths.
Exclusions match whole paths or subtrees. Deduplication keeps the first
selected readable path in sorted order per known executable SHA-256. Files
with unknown hashes stay separate. Exclude superseded versions explicitly
when their bytes differ. Review `excluded`, `unavailable` and `complete`.

`totals` and `modules[].counts` count native functions. `unnamed` includes
blank, default and `FUN_` names. `entry` counts external entry points and
functions called entry. `forwarders` counts thunks and external functions.
These flags can overlap. `eligible` excludes both groups. `semantic_named`
counts eligible functions with non-default names. Evidence buckets across
all functions are `hypothesis`, `strong_hypothesis`, `traced`,
`invalid_evidence` and `unclassified`. A stale trace, malformed marker or
unsupported confidence suffix with no valid marker gives invalid evidence.
`coverage_percent` uses eligible functions with valid evidence as the
numerator. `named_percent` uses semantic names. Both divide by eligible
functions and return null for an empty denominator. Retain the snapshot
version and time range alongside reported results.

With permission to edit and save, open one exact program and call
`batch_annotate_actions` (standard vocabulary `batch_annotate_functions`).
Use its current `file_id` from `modules` and a fresh lowercase UUID.

```json
{
  "project_id": "ghp_example",
  "program": "/Firmware/Module.elf",
  "file_id": "replace-from-snapshot",
  "request_id": "16c89459-e580-4416-bc87-00d9d4cd4a8f",
  "items": [{
    "address": "00401000",
    "expected_native_name": "FUN_00401000",
    "name": "read_header",
    "confidence": "hypothesis",
    "evidence": {"kind": "static", "reference": "review at 00401000"},
    "description": "Reads the fixed header fields."
  }]
}
```

Each of the 1–128 items follows the single annotation rules. Protect existing
analyst notes unless replacement was explicitly approved. Traced evidence
requires a verified saved event. Supply each function once. The result uses
zero-based indices and distinguishes `applied`, `already_applied`, `conflict`,
`rejected` and `unknown`. Check the reason, readback and save status. Valid
edits can succeed alongside rejected items. A single save records the UUID and
outcome even when every item was rejected. It also saves other changes in
that program. Each slice checks the previous receipt before writing. After
timeout or partial completion, reconcile by resending
the same file identity, UUID and identical items in the same order. Check
unconfirmed writes and reload stale names before preparing a new request.

## Compact public API and two vocabularies (#592, source candidate)

The measured published baseline, `v1@ae8dd3e7`, exposed **248 agent-facing
tools**. This *unreleased* source candidate replaces automatic one-to-one
native projection with **closed typed semantic families**. The private
251-name Ghidra inventory is **not** a public Analyzer-G allowlist. Neither the
native inventory count nor the source family count is a measured client
`tools/list` result.

Use `diagnostics(topic="help", subject="<public family>")` to see the family's
currently published operation names. Pass an exact `operation` from that list
to see its input schema and declared effect. Help refreshes discovery metadata
but does not invoke the described operation. Visibility and a reported effect
are not grants; native permissions still apply at invocation. Read and write
remain separate permission surfaces.

The persistent `command` vocabulary is the default (`action`, `behavior`,
`link`); `standard` exposes conventional `function` terminology. Exactly one
public vocabulary is advertised at any time, with native project names and
source bytes unchanged. The setting belongs to Analyzer-G, not Control Panel.
After the owner saves the new vocabulary:

1. In the MCP client, refresh the Analyzer-G tool list (`tools/list`). If the
   client keeps showing the previous list, reconnect Analyzer-G in that client
   and list its tools again. Do not reset the server or its owner setting.
2. Use the names and input schemas from the refreshed list. To verify the active
   vocabulary without running an analysis operation, use `diagnostics` with
   `topic: mode`.

Analyzer-G does not advertise automatic tool-list change notifications. The
vocabulary may change aliases and argument names but does not grant new rights.

### Evidence-aware native function naming

`annotate_action` (`annotate_function` in standard mode) accepts an **exact**
project/program/address, expected native name, semantic function name,
behavior description, confidence and evidence reference. Hypothesis and
strong-hypothesis names receive the readable **suffixes**
`__GUESS`/`__LIKELY` at the **end** of the native
function name (for example `parse_pe_header__LIKELY`).
The highest level `traced` adds `__TRACED` after verification of a saved
Ghidra Debugger event. Supply `runtime_trace` with a project-local
reference such as `/Traces/boot#42`. The engine rechecks the recording,
mapping and code bytes on read. Only use trusted recordings.
The versioned metadata is encoded into that function's native Ghidra comment.
`read_action_evidence` / `read_function_evidence` decode name, description,
level and source reference from the same project. Other names remain
`unclassified`, not falsely proven. The original unmanaged comment requires
an explicit replacement decision and is retained inside the native envelope;
no second Analyzer-G/Panel database is created.

The native write compares the expected function name and original comment
inside the transaction. An unrelated update produces a conflict. Inspect
an ambiguous single write before deciding on another edit. Never infer a
traced result from static analysis or script execution alone.

## Ghidra-owned project transfer (unreleased WIP)

Use `project_transfer_copy(operation="start_cross_project_copy_job",...)` for a
Ghidra-owned durable **copy stage** across exact project IDs with no
overwrite. Even when `mode="move"`, this only stages and verifies a copy;
`source_deletion_performed` and `move_complete` remain `false`. A GZF SHA-256
and native destination path are **not full content equivalence**; no implicit
delete or optimistic retry is authorized. An unknown job status fences both
projects pending a separate reconciliation.

## Primary reverse-engineering workflow: C, recognition, links and traces

This **compact** API does not expose a native tool for each engine method.
Use the selected `command` vocabulary by default and addressable
`diagnostics(topic="help",subject=<public_family>,operation=<variant>)` to
inspect precise selectors and side effects. An operation is only callable when
the upstream Ghidra MCP actually advertises its native capability.

1. **C-like pseudocode.** `action_behavior` with
   `operation="get_high_level_behavior_view"` requires the exact project and
   program plus an `action` address/name or bounded `actions` list (maximum 64).
   This reads native `decompile_function`; its result is Ghidra's recovered
   pseudocode, **not original source C**. The C text, source bytes and raw
   native errors remain intact. Distinguish an individual failed decompilation
   from a partially successful batch. Call native force-decompile only to
   refresh a stale decompiler view, not as the ordinary read path.
2. **Function identification.** Read native signatures, P-code and function
   hashes, compare structural/fuzzy similarity and inspect evidenced native
   recovery candidates. Similarity scores or static heuristics do **not** prove
   function identity or permit automatic rename. Write-side native function
   recovery is a separate permission boundary; use its preview/dry-run and
   inspect the evidence before applying changes.
3. **Calls and linking.** Use `query_action_links` for the *function call*
   relation, `query_references` for *address cross-references*. Use native
   static control/call graphs and `analyze_dataflow` through the bounded
   semantic family when you need indirect edges or producer/consumer P-code
   analysis. External symbols, firmware GUID/services and user-defined semantic
   relations have distinct identities and Ghidra-owned write permissions.
   These are not interchangeable edge types. Full graphs must be bounded and
   machine-readable when used programmatically (`format="json_edges"`).
4. **Tracing versus simulation.** Native `analyze_dataflow` is a static P-code
   value-flow walk (at most 200 steps through the public facade). Native
   `action_emulation(operation="emulate_action",...)` is the command-mode
   isolated native P-code emulator (`function_emulation` in standard mode),
   with bounded registers, memory and steps; its output is simulated execution,
   **not a trace from a
   running target**. Live trace capture is unavailable. A verified saved
   event establishes a single observed instruction within the function.
   It cannot establish the accuracy of the entire description.

## Analyzer-G action nodes, high and low views

The facade calls code units **action nodes**: action address/name,
inbound/outbound action links, action route map, action metadata and
high-/low-level views. These are *not* generic names for data, devices,
external processes, or arbitrary objects. Preserve exact program identities.

- `analysis_status(project_id, program)` shows current analysis state.
- `query_actions(kind="list"|"count"|"search"|"search_advanced",project_id,program,...)`
  consolidates bounded listing, counting and filtering with explicit pagination.
  The standard-mode name is `query_functions`. The old `list_actions` is not
  published in the new source candidate. The historical pagination defect is
  recorded in [issue #240](https://github.com/KobaProduction/Briareus/issues/240).
- `action_behavior(operation="get_high_level_behavior_view",...)` accepts one `action` or multiple
  comma-separated `actions` and can apply an independent timeout per action
  during a batch. Record failures per action rather than inferring success.
- `action_behavior` and `action_read` with their documented enum variants support bounded checks
  of ambiguous instructions/IR, then return to high-level evidence.
- `query_action_links(direction="inbound"|"outbound",...)` and
  `action_read(operation="get_action_route_map",...)` locate control dependencies. Scope by project
  and program; use space-qualified addresses when multiple spaces exist.
- Before semantic mutations, inspect current action identity/metadata;
  update evidence-backed names/types/comments using actual exposed tools,
  save the project and **read back** the materialized result.

Do not bypass Analyzer-G by calling the underlying native adapter merely
to work around an error or an unloaded group. The external analysis engine
and its database are **not** the shared Server workspace.

For manual cross-program references and individual semantic relations, see
the [native relation contract](../../../services/hands/ghidra/README.md#manual-cross-program-navigation-and-semantic-relations).
Use explicit review provenance and save/readback.

## Worker/session errors and safety blocks

An idle session released or worker moved does not change canonical
`project_id`. Reacquire the session and program from the persistent project;
do not spin up duplicate imports. `recover_worker` can cancel in-flight
requests and restart a worker — this is **not** an ordinary retry mechanism.
`set_worker_max_heap_mb` changes persistent JVM Xmx and may kill the worker;
it is not a container RSS/cgroup limit. Confirm authorization, impact and
saved state before using lifecycle mutations.

[Issue #378](https://github.com/KobaProduction/Briareus/issues/378)
records a *pre-tool policy block* of `open_project` on an existing project.
The backend was **not reached**; this proves no target-program failure.
Record sanitized operation and exact rejection, check policy/authority,
do not repeat blindly or switch tools to evade the block.

For repeatable script execution and long jobs, read
[Analyzer-G scripting/job contract](analyzer-g-scripting.md)
**before** launching a script. Dependency-scoped jobs:
[Ghidra Hand](../../../services/hands/ghidra/README.md#project-wide-native-analysis-sweep).

**Acceptance:** original project remains authoritative, exact program
is selected, requested behavior evidence is saved/read back, and no
unrelated worker, program or provider state is changed.
