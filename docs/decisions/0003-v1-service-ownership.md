# ADR 0003: V1 service and Hand ownership

**Status: Accepted.** This decision defines the independently deployable V1 service/Hand boundary. Current implementation details and catalog membership remain in the [service](../services/README.md) and [Hand](../hands/README.md) owner indexes.

## Context

The monolithic MCP Bridge and separate Files, Terminal, Curl and Management concepts obscured runtime ownership and coupled unrelated service lifecycles. V1 uses a public Gateway, independently deployed core services and optional capability-specific MCP Hands.

## Decision

1. Core applications and Dependencies have separate service owners. Each optional MCP Hand owns its source, public contract, Compose/build inputs, dependency lock, runtime policy, data and lifecycle.
2. A Hand's presence in source or a catalog does not prove it is deployed, connected, enabled, authorized or callable.
3. The Control Panel is an optional human administration/observation client. It does not own MCP execution, provider credential resolution, another Hand's data or the public invocation journal.
4. Provider accounts and policies remain with their enforcing Hands. Reusable shared libraries provide typed mechanisms only; they do not become universal account, policy or persistence owners.
5. The Server Hand combines file access, terminal execution and durable jobs. Do not create separate Files, Terminal or Curl MCP services to reproduce another architecture.
6. Gateway owns public ingress, authorization boundary, routing and the public MCP invocation journal. External OIDC remains the human authentication authority.
7. Each service owns its Compose/build/dependency contract. Shared-library consumers and Watch Paths follow actual source dependencies; a change to one Hand does not imply restarting unrelated services.

## Consequences

Use the live owner documentation and source-owned service directories as the current inventory. Avoid static Hand counts and duplicated architecture overviews. Verify saved deployment settings separately from source definitions. Optional future Teams/Projects/Nodes and agent-session concepts are documented separately and do not alter this accepted V1 boundary.
