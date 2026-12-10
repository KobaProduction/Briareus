# ADR 0004: Runtime independence from Control Panel

**Status: Accepted target architecture (operator decision, 2026-12-07);
owner-local runtime implementation deployed, full operational acceptance and
legacy reconciliation pending [#594](https://github.com/KobaProduction/Briareus/issues/594).**

## Context

Separate images and deployments do not guarantee runtime independence.
Before the #594 migration, provider credentials, invocation policies and
audit in V1 relied on Control Panel API. API replacement could disrupt
requests (#588). Skills
Manager already demonstrates independently owned domain persistence and
a panel acting as management client. The external Serena provider cutover (#589) demonstrates independent
upstream-provider and native Hand lifecycles; V1 does not own an Engine service
family (see [ADR 0005](0005-external-native-providers.md)).

## Decision

Control Panel UI/API must be removable without stopping already configured
Gateway or Hands. Move runtime authority, domain persistence and management
contracts to the appropriate capability owners. Reuse existing infrastructure
and focused native libraries; do not recreate mandatory administration under
another service name. Direct database access means the owner's own data,
not arbitrary access to the panel's or another owner's schema. Preserve
identity, least privilege, encrypted credentials, revocation and audit.

**Public MCP audit owner — operator refinement 2026-12-07:** Gateway
collects the authenticated ingress/egress envelope and verified protocol
outcome without reverting to an MCP-to-MCP proxy. Native Hands retain
execution diagnostics, independent OpenTelemetry export and durable native
job/worker evidence; they do not have to report individual public MCP calls
to Control Panel API. Panel becomes an authorized reader of Gateway audit,
not its storage authority. Migration must preserve the ongoing Gateway audit and verify the owner
cutover before disabling legacy delivery. Older Panel history can be retired
with its obsolete readers; no permanent migration-only archives are required.
The detailed binding contract and migration boundary are owned by
[core runtime](../core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07);
acceptance is owned by [testing](../operations/testing.md).

This supersedes decision 3 of [ADR 0003](0003-v1-service-ownership.md) as
the target while preserving its historical description of the existing
implementation. It does not import V2 architecture.

## Consequences

Administrative downtime is independent of normal MCP execution. Storage,
credential/policy and audit migration requires explicit ownership, secure
access, recovery and cold-start evidence. Do not replace migration with
stale authorization or suppressed errors. Current runtime paths have moved
to owner-local storage and Gateway audit;
schema revisions `0008_retire_panel_audit` and
`0009_retire_panel_compat` retire Panel invocation/logging and former
provider-account/policy/Skills compatibility tables. The migration is
released through the shared V1 branch to every configured node; remaining
runtime recovery evidence is tracked under #594. The operator decided on 2026-12-09 that verified,
superseded audit and migration archives must be deleted, not retained as dead weight.

Deployment isolation is a complementary requirement tracked in
[#595](https://github.com/KobaProduction/Briareus/issues/595), owned by
[build and Watch Paths](../operations/build-and-watch-paths.md).
