# Briareus V1 — architecture and code-structure principles

This document explains **why V1 is divided into these boundaries** and how new code should fit them. It is not a mandate to create the same folder tree in every crate. The [runtime contract](runtime.md) and each service/Hand owner remain authoritative for deployed behavior.

## Bounded contexts and ownership

Gateway, Control Panel UI/API, Dependencies and each MCP Hand are separate application owners. An owner is responsible for its capability's invariants, public contract, private administration, persistence schema, provider access, lifecycle, diagnostics and release inputs. The Panel coordinates human administration through authenticated owner contracts; it does not become a shared business-logic or execution service.

A shared library is justified by a **real reusable mechanism or typed contract with known consumers**. It is not another domain owner and does not gain access to all consumers' databases. Current examples:

- `shared/provider-accounts` — reusable external-provider account and encrypted credential contracts; provider records remain in separate Hand schemas in the node's shared PostgreSQL.
- `shared/tool-permissions` — typed `Deny / Ask / Allow` invocation decisions; each consuming Hand still defines and persists its policy and consent.
- `shared/skills-registry` — bounded import and current-content registry mechanics used by Skills Manager.
- `shared/hand-required/hand-core`, `shared/oidc-verifier` and focused contracts — reusable HTTP, telemetry, identity-verification and wire primitives for explicit consumers.

Do not turn shared code into a global ORM, universal account/policy store, common business service or generic `common` dumping ground. A Hand must not import another Hand's private implementation or query another owner's schema. Shared PostgreSQL infrastructure is not shared application authority.

## Dependency direction inside an owner

Use Clean Architecture/DDD **where it protects a real domain boundary**:

- **Domain:** business concepts, validated value types, invariants, policy decisions and domain outcomes. Keep independent of web frameworks, SQL clients, provider SDKs, Docker and process runtimes.
- **Application:** typed use cases, commands/queries, dependency-injected ports, transaction/idempotency orchestration and application-level errors. Depend inward on domain and port contracts.
- **Infrastructure:** implements the ports using PostgreSQL/SQLx, Valkey, provider HTTP clients, filesystem/process/Docker operations, cryptography and event delivery.
- **Presentation/adapters:** thin MCP, HTTP, WebSocket and UI boundaries. Validate untrusted input, call an application use case, then serialize the typed result into the external protocol.
- **Composition root:** constructs the real adapters and wires the application during startup. Framework configuration does not leak back into the domain.

A small Hand or technical helper does not need artificial empty `domain/application/infrastructure` directories. Do not invent an entity or aggregate for every socket, SDK method or transport callback. Create an abstraction when it protects a real invariant, separates an actual dependency or removes demonstrated duplication. A mechanical file split that leaves the same outward dependencies is not an architectural refactor.

## Contracts and errors

Briareus-owned backend and Hands use Rust with explicit types; the current UI uses TypeScript/Vue and its established feature-sliced structure. Keep request/response DTOs, provider models, domain types and persistence rows distinct where their semantics differ. JSON is an external serialization format, not a reason to make internal application contracts untyped maps.

At protocol boundaries, preserve the actual MCP, OIDC, HTTP, event and provider contracts. Represent success, business failure, protocol failure and unknown outcome distinctly. Do not hide business errors in successful MCP text, convert unverified outcomes to success, or retry a mutation merely because a connection ended. Use stable operation identity, bounded payloads, explicit revisions and idempotency where the contract requires them.

Change a public API/schema deliberately and update its real consumers together. Do not retain obsolete aliases or compatibility fields solely because an old implementation once used them; do preserve genuinely required external wire/storage contracts. A tool name, account selector, Project UUID or node identity is not authorization by itself.

## Events, state and UI

The authoritative owner writes durable state before emitting an event. Subscribers observe and reconcile; they are not required for the operation to execute. Reconnect uses an authoritative snapshot/revision/cursor rather than assuming every event was delivered. Bound queues/fanout and expose stale/unavailable states.

Control Panel UI follows the current feature-sliced structure: app → pages → widgets → features → entities → shared. Features own user workflows, entities own domain-facing UI state and transformations, widgets compose features, and shared contains reusable UI/transport primitives. Avoid cross-slice imports and bypasses through private implementation paths. Use the actual Vite/HMR and browser loop for UI work; do not make a production deployment or full CI run the visual feedback cycle.

## Refactoring and verification

Refactor around the real issue and owner contract: simplify domain boundaries, typed APIs, dependency direction, duplicated logic and cognitive complexity. Remove hardcoded assumptions when they conflict with the source-owned catalog or actual configuration. Do not perform a broad rewrite merely to match a diagram, language trend or V2 file layout.

Validate **behavior and contracts**: business rules, authorization boundaries, failure cases, data integrity, real consumers and known regressions. Avoid tests of test runners, duplicated snapshots or repeated full suites whose inputs did not change. Run the required native Quality Gate at the coherent integration/release boundary; retain mandatory hooks. Static success, a healthy container and authenticated consumer acceptance are different evidence.

The design inspiration comes partly from the retired V2 Clean Architecture/DDD proposal, but V1 uses its existing Rust services and actual bounded contexts. It does not import V2's Python rules, Rauthy, Node Access/Cedar implementation, source layout or mandatory gRPC/WSS protocol.
