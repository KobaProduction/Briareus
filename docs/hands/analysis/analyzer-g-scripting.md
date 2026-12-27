# Analyzer-G — scripted analysis and job safety

**Owner:** [Analyzer-G](analyzer-g.md), [Briareus Server/jobs](../server.md).
This document contains **Briareus API-specific** operations. General methodology belongs to the standalone AI Agent Workflow
`reverse-analysis` Skill.

## Critical: scripts execute only through durable managed jobs

[Issue #388](https://github.com/KobaProduction/Briareus/issues/388)
records a former synchronous script request timing out while native work
remained in flight. It returned no durable `job_id`, making a retry unsafe.

Ghidra Hand owns native `start_script_job` and `start_behavior_job` with
durable UUID/status/output/cancel. Confirm their actual availability in
the public catalog. If managed execution is unavailable, report that
capability as unavailable. Do **not** invent job IDs or bypass the Hand
using direct native requests, unmanaged Server wrappers or duplicate databases.

## Exact public tools and permissions

Through the Analyzer-G decorator the only public Java execution operation is
`start_managed_script_job(job_id, project_id, program, source, args?, timeout_seconds?)`
with `source={"kind":"inline","code":"..."}` or
`source={"kind":"stored","script_name":"Review.java",
"source_sha256":"<reviewed digest>"}`. It is published only when both the
Analyzer and native Ghidra owner advertise matching managed job permissions. Generate and retain one UUID
before submission. Reuse it for identical retries; different arguments
with that UUID are rejected. The script runs only through the durable
job executor, not an ordinary direct RPC. The code is authorized Java
execution; there is no dry-run or sandbox guarantee. The timeout is the
outer HTTP deadline, not proof of native termination. Ghidra Hand
also supports stored Java sources under the existing Server workspace
`analysis-scripts/<project_id>/` directory. Discover them with
`script_source(operation="list_scripts",project_id)`, review the exact source
with `script_source(operation="read_analysis_script",project_id,script_name)`,
and submit the **same** `start_managed_script_job` with `source.kind="stored"`,
the reviewed source SHA-256 and a retained UUID.
Use Server file operations or the owner contract's reviewed source install; do not infer
that the native engine's old global script directory is already migrated.
This scopes source selection, not the privileges of Java execution.
The synchronous script aliases `run_analysis_script_inline` and
`run_analysis_script` are not public capabilities. The native Java
execution route remains private to Ghidra Hand's managed job executor.

For native behavior batches use `behavior_job(operation="start_behavior_job",
job_id,project_id,program,actions,timeout_seconds)` with the same Ghidra-owned
UUID safety boundary. Do not invoke old direct `start_script_job` or
`start_stored_script_job` through the public Analyzer-G `tools/call` surface.

Before execution, verify the project, exact open program, scope, source
identity and permissions. Inspect `diagnostics(topic="storage",project_id)`: engine
storage, compilation cache and Server workspace are distinct. Inline
execution is **not** installation. Use authorized uploads; do not overwrite
unrelated scripts or write into engine internals.

## Job execution, result and recovery

Retain the `job_id`, project/program, source identity and execution budgets.
Inspect `job_query(operation="job_status",job_id)` and
`job_query(operation="job_read",job_id,cursor,max_bytes)` before retrying. Results use retained UTF-8 byte-cursor chunks, not live stdout.
For one-shot behavior or script jobs, `job_control(operation="job_cancel",job_id)` after
dispatch stops the local wait and records an unknown native outcome,
not a confirmed Java interrupt. Project analysis jobs instead cancel
cooperatively at confirmed boundaries. Recovery of the
worker requires explicit authorization. A journal reopened after a crash
does not dispatch the prior request again.
When advertised, `start_project_analysis_job` supports native recovery, firmware
import and semantic stages, C export and resume with a new UUID. Consult the
[Ghidra job contract](../../../services/hands/ghidra/README.md#project-wide-native-analysis-sweep)
for exact parameters, scope and evidence. A bounded pass proves neither full
firmware coverage nor a resolved runtime call.
`job_query(operation="verify_project_analysis_job",project_id,job_id)`, when advertised,
checks retained C artifacts and journal evidence, not current native state.

Use `job_query(operation="job_list",project_id,offset,limit)` to discover retained records. Job retention and storage budgets are owned by Ghidra Hand; administrators can read and change them in Control Panel. Unlimited retained-record count does not disable identity or output-byte ceilings.
Only after exporting or otherwise preserving needed output, explicitly
call `job_control(operation="job_discard_output",job_id,output_sha256)` for a confirmed terminal
job. This discards the output, not the durable UUID and deduplication
identity. A discarded result is not a successful rerun.

Exit 0 alone is insufficient: verify MCP result, coverage and saved state.

A client timeout is **not** proof that the script stopped. Check
`project_read(operation="project_session_info",project_id)` and the managed job first; do not pile another
run onto a worker with an in-flight operation. Worker recovery is an
explicit disruptive decision, not a substitute for deduplication or
a normal cancel. Preserve unsaved analysis and get operator approval.

Prefer read-only scripts. Mutations require narrow authorization and
save/readback. Report actual coverage and persistence, not elapsed-time
progress estimates. Execution owner: [Ghidra Hand](../../../services/hands/ghidra/README.md).

**Acceptance:** durable job identity, results and logs without replay,
preserved canonical project and verified analyzer success. Report unavailable
managed execution explicitly.
