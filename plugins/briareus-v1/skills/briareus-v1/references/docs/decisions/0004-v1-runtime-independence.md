# ADR 0004: Runtime independence from Control Panel

**Status: Accepted target architecture (operator decision, 2026-12-07).
Implementation and acceptance pending [#594](https://github.com/KobaProduction/Briareus/issues/594).**

## Context

Separate images and deployments do not guarantee runtime independence.
Provider credentials, invocation policies and audit in V1 still rely on
Control Panel API. API replacement can disrupt requests (#588). Skills
Manager already demonstrates independently owned domain persistence and
a panel acting as management client. Serena Engine separation (#589)
demonstrates independent engine and Hand lifecycles.

## Decision

Control Panel UI/API must be removable without stopping already configured
Gateway or Hands. Move runtime authority, domain persistence and management
contracts to the appropriate capability owners. Reuse existing infrastructure
and focused native libraries; do not recreate mandatory administration under
another service name. Direct database access means the owner's own data,
not arbitrary access to the panel's or another owner's schema. Preserve
identity, least privilege, encrypted credentials, revocation and audit.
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
stale authorization or suppressed errors. Existing panel dependencies
remain documented until removed. Exact schema/API design and migration
sequence are to be reviewed as part of #594.

Deployment isolation is a complementary requirement tracked in
[#595](https://github.com/KobaProduction/Briareus/issues/595), owned by
[build and Watch Paths](../operations/build-and-watch-paths.md).
