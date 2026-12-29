# Ghidra

Select the exact project and program before analysis. Check the worker and any running jobs before changing a project session. Use direct tools for routine reads and managed jobs for long operations. Verify the outcome of an interrupted write before retrying.

Call `get_help` with the exact published tool name and optional operation for
its current input schema and your instructions. Personal guidance cannot grant
additional permissions. Edit it in the Instructions tab of the Control Panel.

## Semantic annotations and coverage

Ghidra Hand owns the schema, evidence checks, retry handling and coverage
calculation. Analyzer-G maps the same operations to its selected vocabulary.

- Call `project_statistics` for one open project. Scope with `tree` or exact
  `paths`, omit superseded builds with `exclude_paths`, supply known
  `reference_paths` and use `deduplicate` for identical executables. Check
  `complete` and `unavailable`. Coverage counts eligible functions with
  valid managed annotations. `named_percent` includes other semantic names.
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
