# Analysis Hands — radare2 and Ghidra

**Catalog:** `analysis-r` (Analyzer-R), `analysis-g` (Analyzer-G), `radare2`, `ghidra`. The four names are four distinct deployable Hands, not one legacy analysis service.

| Hand | Responsibility | Source |
| --- | --- | --- |
| Analyzer-R (`analysis-r`) | Proxy/unified analysis interface over native radare2 | [README](../../services/hands/analysis-r/README.md) |
| Analyzer-G (`analysis-g`) | Semantic decorator of Ghidra Hand MCP | [README](../../services/hands/analysis-g/README.md) |
| radare2 (`radare2`) | Thin Rust MCP client of the independently deployed native radare2 engine | [README](../../services/hands/radare2/README.md) |
| Ghidra (`ghidra`) | Native Rust owner of Java Ghidra workers, projects, jobs and transfers | [README](../../services/hands/ghidra/README.md) |

## Integration boundary — operator decision, 2026-12-06

The platform's acceptance target is **complete, usable MCP access to native
analysis capabilities**, not perfect recovery of a particular binary or
firmware image. Native Ghidra (and installed upstream extensions) owns decoding,
decompilation, type inference and data-flow/function discovery. The Java
adapter exposes native operations and preserves evidence; the Ghidra Hand
owns scoped orchestration, jobs, durable state and navigation; Analyzer-G
projects the public semantic vocabulary.

- Prefer existing native APIs and extensions. Do not duplicate a native
  analyzer, build a second analysis database, invent board-specific heuristics,
  or change production engine settings to force an expected result.
- Implement missing transport, lifecycle, persistence and evidence contracts;
  expose safe operations for an agent to inspect and supplement unresolved
  analysis. Distinguish manual annotations, conditional static evidence,
  native references and actual runtime observations.
- Accept a platform capability with representative positive, negative and
  persistence tests through the public MCP. Real corpus runs demonstrate
  applicability and diagnostics; exact historical function counts or complete
  recovery of every indirect target are not MCP release gates. Unresolved
  native analysis is a reported outcome, not automatically a platform defect.
- If a native capability is missing or fails despite a correct contract,
  identify its upstream owner and evidence, report the limit, and stop
  speculative recovery. Engine algorithm development is a separate task;
  do not silently expand the integration scope to include it.

See the [Analyzer-G public contract](analysis/analyzer-g.md) and
[Ghidra owner contract](../../services/hands/ghidra/README.md).

## Briareus-native analysis instructions

For ordinary reverse-engineering **methodology** (scope, evidence states,
high-level-first analysis, naming confidence and behavior contracts), the
independent AI Agent Workflow `reverse-analysis` Skill is sufficient.
It does not prescribe any Briareus tool, concrete script call, engine
storage path or provider-specific action vocabulary.

For actual Briareus MCP calls, select exactly the matching tool contract:

- [Analyzer-R](analysis/analyzer-r.md) — native radare2 open-file prerequisite,
  function discovery/decompilers and caller-state errors.
- [Analyzer-G](analysis/analyzer-g.md) — project/session identities, public
  action-node tools, tool groups, program selection and worker safety.
- [Analyzer-G scripting and managed jobs](analysis/analyzer-g-scripting.md)
  — script permissions, persistent storage and **job-only** execution boundary.

These Briareus guides are bundled in the single marketplace project Skill.
They do not require an AI Agent Workflow installation. The former direct
engine-specific instructions do not authorize bypassing Analyzer-G's facade.

Analyzer-R and radare2 are separate deployments. The native radare2 engine requires `open_file` before file-dependent operations; an early `list_files` rejection is caller state and retains an MCP error response, not a process failure. The proxy must not duplicate an alert already classified by the backend.

The external radare2 engine (from KobaProduction/radare2) owns its workspace mount and existing checkpoint volume; its Hand holds neither. The existing external Java Ghidra engine and its project database are outside the Briareus application source and shared Server files. Configure actual reachable upstream URLs; do not create a second Ghidra engine or infer availability from a running facade. Source catalog and discovered live MCP paths are authoritative; native Hand `/mcp` routes and Gateway public endpoints are distinct.

See [MCP connections](../mcp-connections.md) and [deployment](../operations/deployment.md).
