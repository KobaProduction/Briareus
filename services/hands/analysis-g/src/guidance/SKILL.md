---
name: analyzer-g
description: Discover Analyzer-G operations and work with Ghidra projects and programs.
---

# Analyzer-G

- Use diagnostics with {"topic":"search","subject":"project"} to find published tools. Names depend on the active vocabulary.
- Call get_help with {"tool":"project_session"} to list available operations. For one operation use {"tool":"project_session","operation":"open_project"}. Use only currently published names. Pass the selected operation alongside its arguments when invoking a family.
- Older clients can request the same detail through diagnostics with {"topic":"help","subject":"project_session","operation":"open_project"}.
- Select the exact project_id and program before analysis. Use diagnostics with topic project_state and the open project_id to inspect state. Inspect active jobs before closing a project.
- If a tool reports `Program not found`, do not assume the saved program was deleted. Check `project_read(operation=list_project_files, project_id=..., folder=...)` for the exact saved path. If present but not open, call `program_session(operation=load_project_program, project_id=..., path=...)` with that exact path and then retry the read. If absent, report the missing selector and ask for the correct path; do not silently import, reanalyze or save.
- Check the operation effect and permissions before making changes. After an interrupted write, verify the result before retrying. Help never opens or changes a project.
- Distinguish static analysis and emulation from recorded execution. Only mark an observation as traced when supported by a matching trace.

## Personal guidance

Start with get_help({}) for the guide. Read get_help with a tool and optional operation for the exact contract and enabled personal preferences. Legacy diagnostics with topic help and subject provides the same detail.

Developer instructions and tool schemas ship with the code. Personal prompts and hints are advisory. They never grant access or change tool definitions. Only the user can edit them in the Control Panel. No MCP operation can save or change these settings.
