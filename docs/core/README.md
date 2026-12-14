# Core architecture and source of truth — Briareus V1

This section separates the **implemented V1 architecture** from optional future concepts. The [runtime contract](runtime.md) and current service/Hand owners describe what exists.

Read in this order:

1. [Runtime architecture and boundaries](runtime.md) — implemented V1 behavior and ownership.
2. [Shared packages and discovery](shared-and-discovery.md) — current shared libraries, leases and consumer boundaries.
3. [Architecture principles](architecture-principles.md) — Clean Architecture/DDD adapted to existing Rust and TypeScript owners.
4. [Optional future directions](product-direction.md) — selected V2 ideas that may be considered later; no implementation commitment.
5. [Control Panel and infrastructure services](../services/README.md).
6. [MCP Hands](../hands/README.md).
7. [Operations](../operations/README.md).

Specialized contracts: [external OIDC](../oidc.md), [MCP client OAuth](../oauth-chatgpt.md), [repository map](../repository-map.md), [architecture decisions](../decisions/README.md).

**Source hierarchy:** implementation and service-owned Compose entrypoints determine what exists; the documented owner contracts explain intended behavior; generated Compose and saved Coolify settings require separate verification; a healthy container does not prove end-to-end acceptance. Historical documents cannot override the live V1 contract.

V1 on `v1` is the only actively developed implementation. V2 is a retired experimental prototype; its code and agent instructions are not maintained. Do not port its implementation or assume its proposals are required. Selected product ideas are optional and documented separately in [product direction](product-direction.md).
