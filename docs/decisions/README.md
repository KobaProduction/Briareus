# Architecture decisions — Briareus V1

These ADRs record **current accepted architectural boundaries**. They complement the live [runtime contract](../core/runtime.md) and service/Hand owner documentation; they are not a historical migration archive or a parallel roadmap.

| Decision | Status | Current authority |
| --- | --- | --- |
| [0003: V1 service ownership](0003-v1-service-ownership.md) | **Accepted** | [Core runtime](../core/runtime.md), [service owners](../services/README.md), [Hands](../hands/README.md) |
| [0004: Runtime independence from Control Panel](0004-v1-runtime-independence.md) | **Accepted within #594 scope** | [Core runtime](../core/runtime.md#runtime-independence-from-control-panel) |
| [0005: External native providers](0005-external-native-providers.md) | **Accepted** | [Serena Hand](../hands/semantic.md), [Analysis Hands](../hands/analysis.md) |

Add or update an ADR when a current owner boundary, security decision, persistence model or runtime protocol needs a durable rationale. Keep optional future ideas in [product direction](../core/product-direction.md), not in binding implementation decisions. V2 is retired; do not create or maintain V2-specific ADRs.
