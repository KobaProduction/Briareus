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
the [runtime independence contract](../core/runtime.md#runtime-independence-from-control-panel).
Administration is a client of the owner, not a runtime dependency. A profile
or group selection must not duplicate tools per target/account or implicitly
grant write permission. Keep the supported inventory distinct from the
effective published inventory.

By default, Hands publish policy-admitted capabilities in `tools/list`.
**Grafana module/permission separation:**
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

## Reusable tool-level permissions

The optional Rust kernel in [`shared/tool-permissions`](https://github.com/KobaProduction/Briareus/blob/v1/shared/tool-permissions/README.md) defines `deny / ask / allow` at the individual MCP-tool invocation boundary. It separates a module's *catalog visibility* from current *tool execution admission*, preserving disabled tools and owner dependency decisions. Grafana is the first consumer; other Hands may use it when they implement their own owner policy and consent. A common library does **not** make Grafana-style inline prompts mandatory on any other Hand. A 15/30/60-minute decision in an agent's chat belongs to the chat workflow, not an automatically granted Hand permission. Grafana MCP Apps remains a valid one-operation Ask path when Inline is enabled.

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

## Universal agent guidance (`get_help`)

Every V1 Hand publishes the same read-only `get_help` MCP operation. Calling
`get_help({})` returns the bundled Hand guide and one combined base/user instruction. Calling it with
`tool` returns the selected *published* tool schema, and `operation` selects
only a variant declared by that schema. It does not execute the selected tool,
expand its visibility, grant permissions or require Control Panel availability.
The Hand must enforce its own published-catalog policy during lookup.

The shared `briareus-guidance` contract keeps two distinct layers:

- **Base:** shared editable prompts for the Hand/tool/operation. Bundled startup instructions seed the default base prompt; the packaged guide remains code-owned.
- **User:** optional, ordered personal prompts and hints selected by Hand,
  tool and operation. The Gateway supplies a signed caller proof; the Hand
  verifies it and reads only that caller's rows. Personal text cannot override
  base safety constraints, tool schemas or authorization.

Each Hand stores user guidance and its change journal as `agent_guidance` and
`agent_guidance_events` in its **own PostgreSQL schema**. The common library
provides the typed storage and authenticated private API; it does not own a
central database or an independent service. Each Hand has an Instructions tab
in Control Panel. The Panel forwards authenticated requests from
`/api/guidance/{hand}` to `/internal/{hand}/v1/guidance` on the owner.
Neither Panel component is on the MCP execution path.

The editor reads the published tool catalog with both guidance layers. A new
tool inherits a generated prompt and hint until its base layer is explicitly
saved. An empty saved layer suppresses these defaults. If a tool or operation
disappears, its saved entries remain available in the retired list. Restoring
the same key reactivates them. A confirmed deletion removes only the chosen
layer after the Hand rechecks the catalog.

Analyzer-G copies legacy guidance and audit rows into the shared format before
dropping the old tables in the same transaction. An existing row in the new
store takes precedence. Storage uses stable native keys across display aliases.

### Base and user prompt budget

The shared PostgreSQL setting `public.agent_guidance_configuration.default_chars`
defaults to 200 Unicode characters per target. Per-Hand target overrides live
in `public.agent_guidance_target_limits`. The Instructions tab edits the
shared default and individual limits. Enabled base prompts and the signed-in
user’s enabled prompts share each target’s budget. Hints and disabled entries
do not count. Reducing the default preserves existing entries. Raise the
target limit or shorten the text before saving an over-budget profile.

Authenticated Panel users with server access can change shared base prompts.
Personal entries are always bound to the authenticated caller. The Hand
combines applicable Hand, tool and operation prompts in `get_help` and returns
hints separately as advisory metadata.
