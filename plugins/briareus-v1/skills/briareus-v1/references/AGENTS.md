# Briareus V1 — agent entrypoint

**Scope:** this file applies to the actively developed source on branch `v1`. V2 is a retired experimental prototype; do not maintain its code, deploy it or use its `AGENTS.md` as V1 implementation authority. Only selected concepts from V2 documentation may be considered as optional future directions in [product direction](docs/core/product-direction.md). For Git and Server workspace operations, read [the active V1 Git/worktree policy](docs/operations/git-and-worktrees.md) before acting. That document owns the canonical checkout name, repository reuse, worktrees and cleanup; do not rely on a parent workspace file.

## Read by ownership, not by filename search

1. For any change: [project introduction](README.md), [documentation index](docs/README.md), and [core runtime architecture](docs/core/runtime.md). For architectural changes also read [V1 architecture principles](docs/core/architecture-principles.md).
2. For public ingress, UI, API or shared dependencies: [core services](docs/services/README.md), then the corresponding service's `README.md`.
3. For MCP behavior, browser, Git, files/jobs, analysis, telemetry or semantic tools: [Hands](docs/hands/README.md), then the specific Hand's `README.md`.
4. For Compose/Coolify, identity configuration, Git and data changes: [operations](docs/operations/README.md) and [deployment owner](https://github.com/KobaProduction/Briareus/blob/v1/deploy/README.md).
5. For migrations/tests: [test contracts](https://github.com/KobaProduction/Briareus/blob/v1/tests/README.md), [API test backends](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md) and [local quality gate](docs/operations/testing.md).

For Control Panel operational views follow the binding
[interactive administration event-delivery contract](docs/core/runtime.md#interactive-administration-and-owner-events):
use authenticated owner snapshots and shared events rather than per-tab polling
or redundant Refresh actions. This decision is independent of #594 runtime
migration and does not make the Panel a required MCP service.

For Control Panel frontend work, the binding [local UI development workflow](docs/operations/local-ui-development.md) requires a local Vite/browser loop with an isolated real API fixture where possible. Agents must **not repeatedly invoke CI/CD, full aggregate Quality Gates or production deployment just to check UI edits**. Run targeted local tests during iteration; perform the existing mandatory full native Quality Gate at a coherent release boundary. If real external OAuth login is indispensable, request the operator's participation instead of weakening deployed authentication.

**Scope boundary — Grafana only:** Inline chat approval is an optional,
Grafana Hand-owned workflow for an eligible **write** in its administrator-
configured `Ask + Inline` mode. It is **not** a general Briareus approval
requirement. Never request Grafana-style inline confirmation for ordinary
reads or other Hands (Server, GitHub, GitLab, Coolify, SigNoz, etc.).
Each Hand follows only its own existing owner permission and confirmation
contracts. A chat message does not override the relevant Hand's authorization.

For public MCP tool changes, follow the binding [catalog contract](docs/hands/tool-catalog.md): one semantic operation, explicit target selection, owner-managed exposure and invocation enforcement.

Read any adjacent owner domain required by the change; never substitute a historical migration note for an active owner contract.

## Version and runtime boundaries

- V1 has independently deployed core services and **optional MCP Hands** (discover the current catalog from their own `docker-compose.yaml` under `services/`). Source presence does not mean deployed or healthy.
- **Control Panel UI/API are optional administration clients, not MCP runtime dependencies.** Follow the accepted [runtime independence contract](docs/core/runtime.md#runtime-independence-from-control-panel) and [ADR 0004](docs/decisions/0004-v1-runtime-independence.md). Provider credentials and policies remain with their enforcing Hands; Gateway owns public invocation audit. No independent Management service. **Server Hand** owns files, terminal and jobs; no separate Files/Terminal/Curl MCP services. `curl` is only an optional terminal utility. The external identity provider owns human sign-in/tokens.
- V2 proposals such as Teams, logical Projects, platform-wide human roles, cross-Hand AgentSessions, centralized Node management and platform-wide approval modes are optional future directions, not current V1 requirements. Existing Playwright browser sessions and Hand-specific permission policies remain current V1 capabilities; do not generalize them into a platform-wide model. Do not port V2 Python source, Rauthy, Node Access/Cedar runtime, separate Files/Terminal Hands or mandatory gRPC/WSS architecture.

## Implementation language

- **Do not add Python code to Briareus V1.** New Briareus-owned backend, Hand, CLI, build/deployment tooling, generators, scripts, adapters, wrappers and native test harnesses must use Rust. UI remains TypeScript; declarative configuration and ordinary shell command orchestration are not a new implementation runtime. Do not introduce Python launchers for Rust tools.
- Briareus-owned backend, Hands, CLI, build/deployment tooling, generators and native test harnesses use Rust; the UI uses TypeScript/Vue. The external Serena provider is independently maintained and retains its own runtime. The Server Hand may execute user-owned Python projects; that does not make Python part of Briareus implementation. Preserve the existing native Quality Gate and do not introduce a Python implementation layer.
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

## MCP ownership boundary

Keep each Hand's tool declarations, catalogs, tool-specific handlers, embedded Skills, prompt text, policy messages, provider-specific settings and migrations in its own service. Do not add any of those to `shared/`. Shared crates accept owner data through typed interfaces and provide reusable transport, authentication, persistence, dispatch infrastructure and genuinely common operations such as `get_help`. Use a focused wire contract under `contracts/` when an administrative client must share a schema. Keep provider implementations out of those contracts.

Before extending a shared interface, document why the capability is reusable and list consuming images from the [build audit](docs/operations/build-and-watch-paths.md). Never add a new Hand to a compiled catalog. Register its validated identity at runtime. Isolate tests in dedicated test modules outside production COPY inputs. The CI test `scripts/quality-native/tests/shared_boundaries.rs` checks packaged assets and common Rust declaration forms. Review the semantics of changes as well.

## Native analysis integration scope

For analysis work, follow the binding [integration boundary](docs/hands/analysis.md#integration-boundary).
MCP capability completeness is not perfect native analysis. Keep engine
algorithm development and board-specific recovery outside ordinary integration.

## GitHub issue hygiene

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
