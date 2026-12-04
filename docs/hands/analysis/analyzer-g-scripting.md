# Analyzer-G — scripted analysis and job safety

**Owner:** [Analyzer-G](analyzer-g.md), [Briareus Server/jobs](../server.md).
This document contains **Briareus API-specific** operations. General
reasons to automate, proof levels and semantic naming are owned by the
standalone AI Agent Workflow `reverse-analysis` Skill.

## Critical: do not launch an unmanaged synchronous script

[Issue #388](https://github.com/KobaProduction/Briareus/issues/388)
records a direct `run_analysis_script_inline` call timing out while
the analysis worker still had an in-flight operation. No durable
`job_id` was returned, so repeating the call risked duplicate heavy work.

The native migration candidate implements `start_script_job` (inline Java)
and `start_behavior_job` with durable UUID-based status/output/cancel.
Confirm availability in the actual deployed tool list; the old deployed
surface did not provide these managed tools. Do **not** invent availability or
claim that synchronous calls returned tracked job identities.

For older deployments, use an authorized **Server Terminal persistent job**
that makes one real Analyzer-G MCP request and preserves logs. Do not
create ad-hoc Python wrappers or duplicate analysis databases. If an
approved runner is unavailable, report the missing capability.

## Exact public tools and permissions

In the native migration candidate, `start_script_job(job_id, project_id,
program, code, args, timeout_seconds)` is available only when both the
Analyzer and native engine allow scripts. Generate and retain one UUID
before submission. Reuse it for identical retries; different arguments
with that UUID are rejected. The script runs only through the durable
job executor, not an ordinary direct RPC. The code is authorized Java
execution; there is no dry-run or sandbox guarantee. The timeout is the
outer HTTP deadline, not proof of native termination. The native candidate
also supports stored Java sources under the existing Server workspace
`analysis-scripts/<project_id>/` directory. Discover them with
`list_scripts(project_id)`, review the exact source with
`read_analysis_script(project_id, script_name)`, and submit
`start_stored_script_job` with that source SHA-256 and a retained UUID.
Use Server file operations to place reviewed source there; do not infer
that the native engine's old global script directory is already migrated.
This scopes source selection, not the privileges of Java execution.
Older deployed versions expose synchronous `run_analysis_script_inline` and
`run_analysis_script`; the tracked execution requirement still applies.

Before execution, verify the canonical project, exact open program, action
scope, reviewed source identity and permissions. Inspect
`get_storage_info(project_id)`: engine script storage, compilation cache
and Server workspace are distinct. Prefer authorized provider upload
where available; inline execution is **not** persistent installation.
Do not overwrite unrelated scripts or write into engine internals.

## Job execution, result and recovery

Retain the `job_id`, project/program, source identity and execution budgets.
Inspect `job_status(job_id)` and `job_read(job_id, cursor, max_bytes)`
before retrying. The candidate returns retained native JSON output after
execution, in UTF-8 byte-cursor chunks, rather than a live stdout stream.
`job_cancel(job_id)` after dispatch stops the local wait and records an
unknown native outcome, not a confirmed Java interrupt. Recovery of the
worker requires explicit authorization. A journal reopened after a crash
does not dispatch the prior request again.
Use `job_list(project_id, offset, limit)` to discover retained records.
Only after exporting or otherwise preserving needed output, explicitly
call `job_discard_output(job_id, output_sha256)` for a confirmed terminal
job. This discards the output, not the durable UUID and deduplication
identity. A discarded result is not a successful rerun.

Terminal exit 0 does not prove Analyzer-G success: verify MCP result,
output, coverage and saved state.

A client timeout is **not** proof that the script stopped. Check
`project_session_info` and the managed job first; do not pile another
run onto a worker with an in-flight operation. Worker recovery is an
explicit disruptive decision, not a substitute for deduplication or
a normal cancel. Preserve unsaved analysis and get operator approval.

Prefer read-only scripts. Mutations require narrow authorization and
save/readback. Report actual coverage and persistence, not elapsed-time
progress estimates. See the [service README](../../../services/hands/analysis-g/README.md).

**Acceptance:** traceable job identity exists, result and logs are
retrievable without replay, the saved canonical project remains intact
and the analyzer's actual success is confirmed independently of process
exit. If managed execution is unavailable, report that limit clearly.
