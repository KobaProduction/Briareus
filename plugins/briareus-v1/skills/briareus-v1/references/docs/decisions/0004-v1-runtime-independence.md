# ADR 0004: MCP runtime independence from Control Panel

**Status: Accepted within the operator-approved scope of [#594](https://github.com/KobaProduction/Briareus/issues/594).**

## Context

The Control Panel is an administration and observation interface. MCP execution, authorization, domain data and durable operation evidence must remain with Gateway and the relevant Hands so Panel maintenance or unavailability does not interrupt already configured MCP capabilities.

## Decision

Control Panel UI/API are optional clients, not runtime prerequisites. Gateway and configured Hands must continue serving their accepted MCP operations without either Panel application. Gateway owns public MCP ingress and invocation audit. Each Hand owns its execution, provider credentials/policies and specialized operation/job state. The Panel uses authenticated private owner contracts and authorized read projections; it is not a credential broker or execution policy engine.

## Acceptance scope

The agreed #594 acceptance stopped both Panel applications on Tambov while Gateway and configured Hands remained healthy; selected authenticated MCP operations continued to work. A physical host cold-start and the extended-outage/revocation matrix were explicitly excluded. Those scenarios are not claimed as passed and are not blockers to the accepted issue scope.

## Consequences

New MCP operations must not synchronously depend on Control Panel availability. Administrative views may become unavailable or stale and must reconcile from authoritative owner state after reconnect. Provider-specific policy and data remain with their enforcing Hands. This ADR describes current V1 behavior; optional multi-Node management concepts remain separate future directions.
