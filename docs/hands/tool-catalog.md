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

By default, Hands publish policy-admitted capabilities in `tools/list`.
**Grafana module/permission separation (operator correction 2026-12-11):**
the module switch alone controls tool discovery. Enabling a module publishes
all its registered read **and write** tools, regardless of permission to
execute them; disabling it removes every tool in that module. Individual
execution denials also do not alter visibility. No hardcoded list of
"core tools" is used to filter discovery: module membership comes from
the owner catalog. The current default set of modules publishes 31 tools
(24 permitted reads plus seven visible but denied writes), instead of the
full 145-tool inventory. The administrator chooses denied, per-call interactive MCP
user approval, or automatic write admission independently. Clients with
MCP form Elicitation receive the native form. Clients without form support
but with MCP Apps may use a bounded, single-action in-chat confirmation card:
the short-lived nonce is widget-only result metadata and the separate
app-only completion tool must never be treated as an independent write grant.
Clients without either capability fail closed with an actionable tool-level
denial. Host-native ChatGPT tool approval is a separate client permission,
not a verifiable server-side consent decision. Neither a denied write nor an
excluded tool may reach Grafana. One-call consent is not persistent access.
Chat-wide or time-limited reusable grants require an independently verified
caller/session identity and revocation boundary; see [#610](https://github.com/KobaProduction/Briareus/issues/610).
Independently validate every `tools/call`, including stale cached names and
composite/indirect calls. Policy failure must not broaden discovery or execution.
Expose explicit dependency and unsupported-operation outcomes. Apply revisions
atomically, preserve settings across restarts and upgrades, and never broaden
access implicitly through migration. Administrator views may inspect the full
inventory without expanding agent privileges. Client-side refresh is required
unless notification-driven rediscovery has been proven for that client.
The [Grafana owner contract](../../services/hands/observability/grafana/README.md#runtime-policy-and-safety)
defines the first managed exposure implementation.

## Inline agent approvals versus owner authorization

The operator-approved [inline chat decision workflow](inline-chat-approvals.md)
is for **non-read operations only**, when the owning admin explicitly selects
inline requests. Reads proceed without consent prompts (subject to normal
module, account and policy access). It uses a compact control **inside the
assistant's message**. Its click produces
an actual new user-role message, so the agent can resume the pending task
with a clearly delimited scope, operation and optional one-hour work window.
This interaction belongs to the **chat user-turn** layer; a callback that
calls an MCP tool directly or only changes the button's label is not equivalent.
The agent must verify the message and preserve the original target/exclusions.
A duration is an upper bound on agent intent, not a background timer or a
server-side capability.

Crucially, a plain user-role message cannot authenticate a Grafana Hand
permission grant. The owner continues to enforce its own policy, current
revision, provider RBAC and explicit per-operation confirmation. A genuinely
reusable one-hour server grant needs a separately authenticated actor,
scoped session principal/resource/tools, expiry, revocation and an auditable
admission boundary; **none exists yet in V1 Grafana**. Never switch global
write permissions to Allow to simulate it. Platform-native tool approvals,
MCP Elicitation and MCP Apps are independent mechanisms: neither their
appearance nor their absence changes the meaning of an inline user turn.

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
