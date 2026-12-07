# Briareus V1 — agent entrypoint

**Scope:** this file applies to source on branch `v1`. The separate `v2` branch has its own architecture and agent policy. For Git and Server workspace operations, read [the active V1 Git/worktree policy](docs/operations/git-and-worktrees.md) before acting. That document owns the canonical checkout name, repository reuse, worktrees and cleanup; do not rely on a parent workspace file.

## Read by ownership, not by filename search

1. For any change: [project introduction](README.md), [documentation index](docs/README.md), and [core runtime architecture](docs/core/runtime.md).
2. For public ingress, UI, API or shared dependencies: [core services](docs/services/README.md), then the corresponding service's `README.md`.
3. For MCP behavior, browser, Git, files/jobs, analysis, telemetry or semantic tools: [Hands](docs/hands/README.md), then the specific Hand's `README.md`.
4. For Compose/Coolify, identity configuration, Git and data changes: [operations](docs/operations/README.md) and [deployment owner](https://github.com/KobaProduction/Briareus/blob/v1/deploy/README.md).
5. For migrations/tests: [test contracts](https://github.com/KobaProduction/Briareus/blob/v1/tests/README.md), [API test backends](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md) and [local quality gate](docs/operations/testing.md).

For public MCP tool changes, follow the binding [catalog contract](docs/hands/tool-catalog.md): one semantic operation, explicit target selection, owner-managed exposure and invocation enforcement.

Read any adjacent owner domain required by the change; never substitute a historical migration note for an active owner contract.

## Version and runtime boundaries

- V1 has **four core services** and **optional MCP Hands** (discover owners by their own `docker-compose.yaml` under `services/`). Source presence does not mean deployed or healthy.
- **Control Panel UI/API must be removable from the runtime.** Follow the binding [runtime independence contract](docs/core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07) and [ADR 0004](docs/decisions/0004-v1-runtime-independence.md). Existing account/policy/audit coupling is migration debt (#594), not a pattern for new Hands. No independent Management service. **Server Hand** owns files, terminal and jobs; no separate Files/Terminal/Curl MCP services. `curl` is only an optional terminal utility. The external identity provider owns human sign-in/tokens.
- V2 Node/Infrastructure/Cedar/grant architecture must not be silently mixed into V1. Live deployment details need independent Coolify/consumer verification.

## Implementation language — mandatory operator decision 2026-12-07

- **Do not add Python code to Briareus V1.** New Briareus-owned backend, Hand, CLI, build/deployment tooling, generators, scripts, adapters, wrappers and native test harnesses must use Rust. UI remains TypeScript; declarative configuration and ordinary shell command orchestration are not a new implementation runtime. Do not introduce Python launchers for Rust tools.
- Existing owned Python sources and CI/quality invocations are transitional migration debt, tracked by [#597](https://github.com/KobaProduction/Briareus/issues/597). Replace them with tested native equivalents and remove retired inputs; preserve the mandatory validation gates until equivalent coverage exists. Do not extend or recreate the legacy Python tooling.
- External upstream engines retain their required native runtime (for example upstream Serena); this exception does not authorize new Briareus-owned Python glue or Python in a Rust Hand. The general-purpose Server toolchain may still run users' Python projects.

## Native analysis integration scope

For analysis work, follow the binding [integration boundary](docs/hands/analysis.md#integration-boundary--operator-decision-2026-12-06).
MCP capability completeness is not perfect native analysis. Keep engine
algorithm development and board-specific recovery outside ordinary integration.

## Work, validation and publication

Use one canonical checkout per repository and linked worktrees for concurrent work. Never modify or delete another agent's unpublished work without explicit owner coordination and recovery assessment. Keep workspace paths stable; do not generate task-named clones.

Change only the owning source/docs and necessary consumers. Preserve explicit runtime configuration, data/volumes, permission boundaries and provider behavior. After coherent edits, use affected tests and mandatory Git hooks; the final aggregate check is documented in [testing](docs/operations/testing.md). Do not weaken gates or conflate static checks with live acceptance.

Do not restart services without operational need and authorization, deploy a retired Legacy resource, expose secrets or perform unrelated infrastructure changes.
