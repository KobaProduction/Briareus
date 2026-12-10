# Public MCP tool catalogs — V1

**Owner:** this document. Applies to all public Hand MCP contracts. The
cross-Hand inventory and implementation audit is tracked by [#592](https://github.com/KobaProduction/Briareus/issues/592).

## Semantic operation and target

One semantic operation has one canonical public tool. A difference only in
the addressed device, node, service, provider account, project, program,
backend or mode is a typed selector, not another copy of the tool. Use
domain-specific selectors and existing identities. A default is permissible
only when the target is unambiguous. No global mutable selection, cross-agent
target switching, or fallback to another resource after an unknown outcome.
A selector is not authority: verify the chosen resource and current grants.

Consolidate equivalent operations after comparing input/output contracts,
side effects, safety and rights. Distinct capabilities and lifecycles may
remain distinct. Never replace typed contracts with an arbitrary executable
dispatcher merely to reduce a number. Preserve native provider and engine
ownership, supported operations and authorization. The
[Playwright backend contract](../../services/hands/web/playwright/README.md#backend-routing)
is an example, not a required schema for other domains.

## Managed exposure

Large catalogs may have administrator-managed categories and individual
tool exclusions. One owning Hand controls the authoritative policy; follow
the [runtime independence contract](../core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07).
Administration is a client of the owner, not a runtime dependency. A profile
or group selection must not duplicate tools per target/account or implicitly
grant write permission. Keep the supported inventory distinct from the
effective published inventory.

Publish only admitted capabilities in tools/list by default, and independently
check every invocation, including old cached tool names and composite/indirect
calls. **Grafana exception (operator decision 2026-12-10):** publish all 145
supported tools while the owner policy is readable, including disabled write
operations; `tools/call` independently denies policy-blocked calls with an
explicit instruction to enable access in Control Panel → Connections. This
discoverability exception never grants permission. Policy unavailability must
not expose an unfiltered catalog or grant access.
Expose explicit dependency and unsupported-operation outcomes. Apply revisions
atomically, preserve settings across restarts and upgrades, and never broaden
access implicitly through migration. Administrator views may inspect the full
inventory without expanding agent privileges. Client-side refresh is required
unless notification-driven rediscovery has been proven for that client.
The [Grafana owner contract](../../services/hands/observability/grafana/README.md#runtime-policy-and-safety)
defines the first managed exposure implementation.

## Mandatory MCP tool result contract

All Briareus-owned Hands must use the **standard MCP JSON-RPC `tools/call`
result contract** from their Rust `rmcp` SDK, not a bespoke status field,
special tool-name handling or HTTP status as the business result. Successful
operations return `CallToolResponse::Complete(CallToolResult::success(...))`
or `CallToolResult::structured(...)` (equivalent complete result with
`isError=false`). An executed tool that fails returns a complete
`CallToolResult::error(...)` with `isError=true`; true protocol failures
use JSON-RPC `error` with a correlated request `id`. Other result states
must use their standard protocol discriminator rather than silently claiming
completion. The Hand must not report a business failure solely as text inside
an otherwise successful result. This applies equally to large images, files,
nested structured payloads, and small responses.

Gateway is the independent enforcement/observation boundary: it correlates
the standard `id`, `resultType` and `isError` / `error` without inspecting
or retaining provider content, using a resource-bounded streaming decoder.
Neither owners nor agents should introduce extra `success` or `error`
response fields, special-case names, or new callback dependencies on the
Control Panel. Every new or changed tool must have tests for successful
and failed standard MCP envelopes, including large and streaming results
where the tool supports them. Audit errors mean the **envelope could not be
verified**, not that the tool itself failed; do not convert them to successes
without evidence.

## Validation

Compare actual source, deployed and client catalogs; report disabled or
unavailable services separately. Measure before/after unique operations,
serialized schemas and reproducible context-size estimates. A tool count
alone does not prove semantic duplication or token consumption. Test common
and distinct target routes, permissions, stale targets and errors, policy
changes, stale catalogs, dependency denial and recovery. Preserve native
functionality and [deployment isolation](../operations/build-and-watch-paths.md).
Do not claim all Hands conform until their inventory and functional
acceptance establish it.
