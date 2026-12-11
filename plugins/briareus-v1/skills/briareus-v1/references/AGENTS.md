# Briareus V1 — agent entrypoint

**Scope:** this file applies to source on branch `v1`. The separate `v2` branch has its own architecture and agent policy. For Git and Server workspace operations, read [the active V1 Git/worktree policy](docs/operations/git-and-worktrees.md) before acting. That document owns the canonical checkout name, repository reuse, worktrees and cleanup; do not rely on a parent workspace file.

## Read by ownership, not by filename search

1. For any change: [project introduction](README.md), [documentation index](docs/README.md), and [core runtime architecture](docs/core/runtime.md).
2. For public ingress, UI, API or shared dependencies: [core services](docs/services/README.md), then the corresponding service's `README.md`.
3. For MCP behavior, browser, Git, files/jobs, analysis, telemetry or semantic tools: [Hands](docs/hands/README.md), then the specific Hand's `README.md`.
4. For Compose/Coolify, identity configuration, Git and data changes: [operations](docs/operations/README.md) and [deployment owner](https://github.com/KobaProduction/Briareus/blob/v1/deploy/README.md).
5. For migrations/tests: [test contracts](https://github.com/KobaProduction/Briareus/blob/v1/tests/README.md), [API test backends](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md) and [local quality gate](docs/operations/testing.md).

For Control Panel operational views follow the binding
[interactive administration event-delivery contract](docs/core/runtime.md#interactive-administration-and-owner-event-delivery--operator-decision-2026-12-09):
use authenticated owner snapshots and shared events rather than per-tab polling
or redundant Refresh actions. This decision is independent of #594 runtime
migration and does not make the Panel a required MCP service.

For Control Panel frontend work, the binding [local UI development workflow](docs/operations/local-ui-development.md) requires a local Vite/browser loop with an isolated real API fixture where possible. Agents must **not repeatedly invoke CI/CD, full aggregate Quality Gates or production deployment just to check UI edits**. Run targeted local tests during iteration; perform the existing mandatory full native Quality Gate at a coherent release boundary. If real external OAuth login is indispensable, request the operator's participation instead of weakening deployed authentication.

For operator approvals in ChatGPT, follow the binding
[inline chat decision workflow](docs/hands/inline-chat-approvals.md):
**never request approval for reads**. Ask only before edits, deletion or other
state-changing actions, and only when the owning service's configured
permission mode requires an inline decision. Keep the request brief and
send a **new user turn** after clicking; resume only within the approved
scope and duration. A user
message expressing a configured write-only work window is an agent instruction, not a
server-side grant. Never substitute it for MCP authorization, silently change
node-wide write permissions, or invoke a protected write from the button.

For public MCP tool changes, follow the binding [catalog contract](docs/hands/tool-catalog.md): one semantic operation, explicit target selection, owner-managed exposure and invocation enforcement.

Read any adjacent owner domain required by the change; never substitute a historical migration note for an active owner contract.

## Version and runtime boundaries

- V1 has **four core services** and **optional MCP Hands** (discover owners by their own `docker-compose.yaml` under `services/`). Source presence does not mean deployed or healthy.
- **Control Panel UI/API must be removable from the runtime.** Follow the binding [runtime independence contract](docs/core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07) and [ADR 0004](docs/decisions/0004-v1-runtime-independence.md). Existing account/policy/audit coupling is migration debt (#594), not a pattern for new Hands. No independent Management service. **Server Hand** owns files, terminal and jobs; no separate Files/Terminal/Curl MCP services. `curl` is only an optional terminal utility. The external identity provider owns human sign-in/tokens.
- V2 Node/Infrastructure/Cedar/grant architecture must not be silently mixed into V1. Live deployment details need independent Coolify/consumer verification.

## Implementation language — mandatory operator decision 2026-12-07

- **Do not add Python code to Briareus V1.** New Briareus-owned backend, Hand, CLI, build/deployment tooling, generators, scripts, adapters, wrappers and native test harnesses must use Rust. UI remains TypeScript; declarative configuration and ordinary shell command orchestration are not a new implementation runtime. Do not introduce Python launchers for Rust tools.
- The former Briareus-owned Python CLI, contract harness and Serena Engine have been retired: native Rust owns Briareus tooling and the independently versioned [`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp) fork owns upstream Serena. The completed migration is recorded in [#597](https://github.com/KobaProduction/Briareus/issues/597). The existing native aggregate quality gate includes a small `.py` source-inventory check; it is not a separate CI framework. Preserve mandatory validation and do not recreate Python tooling.
- Briareus V1 has **no `engines/` service family, owned Engine Docker application or Python source**. Native provider runtimes (Serena, Java Ghidra, radare2) remain independently owned dependencies of their Hands, not extra Briareus services. Their upstream languages are outside the Briareus implementation-language rule; the general-purpose Server toolchain may still run users' Python projects. See [ADR 0005](docs/decisions/0005-external-native-providers.md).

## Serena semantic code analysis — mandatory for refactoring

For Briareus V1 implementation, improvement, dependency cleanup, code deletion,
rename or symbol-level refactoring, **use the Serena MCP Hand** before editing
code. After creating or selecting the task's linked Git worktree:

1. Register that **exact existing worktree** with Serena (`register_project`),
   using a distinct project ID; do not point analysis at the outdated canonical
   checkout or create a new clone. Call `initial_instructions` to start/activate
   its per-project Serena process and verify the project is `running` or `busy`
   (`list_projects`). Reuse a running matching project instead of restarting it.
2. Use Serena's symbol overview, `find_symbol`, references/implementations and
   relevant diagnostics before changing Rust symbols. Use its rename, guarded
   delete and symbol-editing operations where appropriate; verify cross-owner
   consumers and actual entrypoints. For code or file types not supported by
   the active language server, supplement with source-wide import/reference,
   manifest, configuration, CI and test discovery via the Server Hand. **No
   references found in Serena alone is not proof of an unused component.**
3. Run the relevant native/CI contracts and mandatory aggregate validation;
   semantic analysis never replaces runtime, security or deployment acceptance.
   Stop the per-task Serena process when finished if no other work depends on it.

If Serena cannot register, start or analyze the target, report the exact
limitation before making an affected refactor; do not silently substitute
plain text search. Proceed without it only after explicit task-specific
operator approval. This requirement concerns source-code refactoring; it does
not require starting Serena for a purely textual or administrative task.

## Native analysis integration scope

For analysis work, follow the binding [integration boundary](docs/hands/analysis.md#integration-boundary--operator-decision-2026-12-06).
MCP capability completeness is not perfect native analysis. Keep engine
algorithm development and board-specific recovery outside ordinary integration.

## GitHub issue hygiene — mandatory operator decision 2026-12-07

**Work in the existing task; do not create an issue for every step.** An issue
tracks a deliverable or an independently managed long-lived decision, not a
tool call, review phase, UI symptom, component, test, or agent handoff.

1. Before creating an issue, search existing open and closed issues and inspect
   the current task's scope, owner and history. Reuse its body/checklist for
   planned stages and acceptance criteria. Record investigation results, partial
   progress, evidence, blockers, decisions, test receipts and deployment checks
   as **comments on that same issue**. Update the checklist as work advances;
   do not stop after posting an interim report.
2. **Do not create nested/child issues by default.** Do not split audits into
   separate issues for FSD, components, routes, tables, errors or P1/P2/P3
   findings when they belong to the same application-wide review. Group them as
   sections/checklists and comments instead. Fix related defects together where
   dependencies justify it, with scoped tests and owner review.
3. A separate issue requires an **actually independent deliverable** with a
   distinct owner, acceptance or release lifecycle, or the operator's explicit
   request. State why existing issue comments/checklists are insufficient and
   link both sides. Uncertainty alone is not a reason to create a new issue.
4. Never mark a review or implementation issue complete because a subset of
   routes opened, a checklist was written, CI passed, or related fixes merged.
   Close only after verifying the issue's own acceptance criteria and obtaining
   any required owner acceptance. State unresolved scenarios as unverified, not
   silently finished.
5. If duplicate issues were created by mistake, first check for unique work,
   owners and unpublished evidence. Consolidate their useful content into the
   original task, then close only verified redundant issues with a link back;
   do not delete work or lose provenance. No additional issue is needed merely
   to report that consolidation.

These tracking rules apply to GitHub and GitLab tasks. Preserve source-specific
owner contracts and the other agent requirements in this file; do not copy
repository-wide agent rules into issue comments as a second source of authority.

## Work, validation and publication

Use one canonical checkout per repository and linked worktrees for concurrent work. Never modify or delete another agent's unpublished work without explicit owner coordination and recovery assessment. Keep workspace paths stable; do not generate task-named clones.

Change only the owning source/docs and necessary consumers. Preserve explicit runtime configuration, data/volumes, permission boundaries and provider behavior. After coherent edits, use affected tests and mandatory Git hooks; the final aggregate check is documented in [testing](docs/operations/testing.md). Do not weaken gates or conflate static checks with live acceptance.

Do not restart services without operational need and authorization, deploy a retired Legacy resource, expose secrets or perform unrelated infrastructure changes.
