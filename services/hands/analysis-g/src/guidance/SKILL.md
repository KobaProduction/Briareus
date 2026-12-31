---
name: analyzer-g
description: Discover Analyzer-G operations and work with Ghidra projects and programs.
---

# Analyzer-G

- Use diagnostics with {"topic":"search","subject":"project"} to find published tools. Names depend on the active vocabulary.
- Call get_help with {"tool":"project_session"} to list available operations. For one operation use {"tool":"project_session","operation":"open_project"}. Use only currently published names. Pass the selected operation alongside its arguments when invoking a family.
- Older clients can request the same detail through diagnostics with {"topic":"help","subject":"project_session","operation":"open_project"}.
- Select the exact project_id and program before analysis. Use diagnostics with topic project_state and the open project_id to inspect state. Inspect active jobs before closing a project.
- On `Program not found`, check the exact `project_id` and use `project_read` with `operation=list_project_files` and the saved folder to find the program. If authorized, open the exact returned path through `program_session` with `auto_analyze=false` and the published operation (`open_program` in standard mode or `open_project_program` in command mode). Retry the original read. If the file is absent, ask for the correct path. Never import, reanalyze or save automatically.
- For routine naming, type/structure/array edits, register annotations and documentation, use the direct published read/write operations. Managed jobs are for explicit long-running analysis, behavior batches or reviewed scripts, not a fallback for a busy project or a failed direct edit.
- For multiple variable type/name edits in one function, discover the atomic multi-variable operation in the active catalog. Separate single-variable type edits can re-decompile and renumber SSA temporaries; do not switch to scripts or managed jobs to work around stale variable names. Re-read the current function state after an error.
- Check the operation effect and permissions before making changes. Help never opens or changes a project.
- A `ghidra_unavailable` response before dispatch allows a retry after recovery. For `outcome_unknown`, inspect the project or job first. Never repeat an unconfirmed write blindly.
- Distinguish static analysis and emulation from recorded execution. Only mark an observation as traced when supported by a matching trace.

## Coverage and multi-agent edits

Ghidra owns these operations. The two vocabularies use the same schema and project data.

- Use `project_statistics` with the open `project_id` for one native inventory. Limit to `tree` or exact `paths`, omit obsolete folders with `exclude_paths`, supply known `reference_paths` and enable `deduplicate` for identical executables. Check `unavailable` and `complete` before reporting totals. Coverage measures eligible functions with verified managed annotations. `named_percent` also includes pre-existing semantic names.
- For an authorized group of edits use `batch_annotate_actions` (standard `batch_annotate_functions`). Use the exact open program path, its `file_id` from the snapshot, a fresh lowercase `request_id` UUID and 1–128 `items`. Each item uses the single annotation fields including the current `expected_native_name`, unsuffixed `name`, `address`, `description`, `confidence` and `evidence` with `kind` and `reference`. The batch saves the program once. Obtain authorization for saving before calling.
- Check each status, reason and `saved`. Re-read conflicts before making a new decision. On timeout reconcile with the identical batch and UUID. Even a completely rejected batch records its UUID. Use a fresh UUID for a revised decision. Never change the payload on retry. Inspect `unknown` or unsaved results before further changes.

## Personal guidance

Start with get_help({}) for the guide. Read get_help with a tool and optional operation for the exact contract and enabled personal preferences. Legacy diagnostics with topic help and subject provides the same detail.

Developer instructions and tool schemas ship with the code. Personal prompts and hints are advisory. They never grant access or change tool definitions. Only the user can edit them in the Control Panel. No MCP operation can save or change these settings.
