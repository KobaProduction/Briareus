# Control Panel — UI and API

**Owners:** `services/control-panel/ui` and `services/control-panel/api`. These are independent applications, not one Management runtime.

## UI

Operational dashboards must follow the
[interactive event-delivery rule](../core/runtime.md#interactive-administration-and-owner-event-delivery--operator-decision-2026-12-09):
owner-backed snapshots over the authenticated Gateway-proxied WebSocket,
no per-view MCP polling or redundant Refresh controls. An optional Panel outage
cannot affect Gateway/Hand execution.

The static Vue SPA is served at `/admin/*` through Gateway. It consumes the Gateway-owned browser session, keeps only the session view and request nonce in memory, and never holds provider tokens or OAuth transactions. UI preferences and telemetry have separate non-authoritative storage rules.

## API

The [mandatory runtime independence contract](../core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07) makes UI/API optional administration clients. Provider credentials and invocation-time policies are owned by their Hands; public invocation audit is owned by Gateway. The Panel API owns active administrative snapshots; historical provider, policy, Skills and audit copies are retired in schema revisions 0008–0009. New code must not add an operational dependency on the panel. Keep administration authenticated and owner-scoped; use the owners' management contracts, not cross-owner database access.

Gateway forwards `/api/*` to Control Panel API and routes realtime and Browser Operator WebSockets. API obtains a verified identity from the private Gateway contract, checks node role and expiry, administers selected provider accounts through authenticated owner endpoints, reads Gateway-owned invocation audit, and retains its own administrative data. Revisions `0008_retire_panel_audit` and `0009_retire_panel_compat` retire only obsolete Panel audit and owner-compatibility tables, preserving active administrative snapshots and independent Gateway audit.

The provider Hands are authoritative for migrated accounts, Git/GitLab/SigNoz runtime
policies, and Grafana tool policy. Server additionally owns terminal limits;
Playwright owns external-browser runtime policy and managed sessions. The Panel
is an administrative HTTP client of those owners; a Panel outage does not
authorize cached or default write permissions for their runtime operations.
Server is optional per node. When it is unavailable the Panel reports
terminal settings as unavailable rather than displaying or modifying an
obsolete Panel policy row.
The API **defaults to PostgreSQL**, with SQLx and the native schema baseline. SQLite can be **explicitly selected for local/test** with its own migration path; it is not a silent fallback in production. Failed migrations must not silently drop or reset application tables. See [database and tests](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md).

API/Gateway read the shared `BRIAREUS_SERVICE_TOKEN` for private service communication. Gateway alone owns OIDC and provisioning. API obtains node and public-origin metadata from Gateway and has no provider configuration. A Hand obtains explicitly selected provider access from its encrypted owner-local PostgreSQL state; it neither calls the Panel to resolve credentials nor accesses the Panel legacy schema.

## Grafana tool policy

The Grafana connection account editor has a Permissions section that is a
client of the Grafana Hand's private management contract. The Hand owns durable policy in its own PostgreSQL schema,
including enabled categories, individual tool exclusions, write permission and
revision. The panel displays the full supported inventory and effective permitted-call
count; the Hand lists all read and write tools of enabled modules while the
full inventory stays in the administrator editor. Write permissions and
per-tool execution denials do not change discovery; the Hand independently
rejects forbidden calls before reaching Grafana. Stale updates return HTTP 409. The
current API requires a complete policy payload with `default_write_permission`
(`deny / ask / allow`), tool overrides, exclusions and inline preferences;
old boolean write flags and partial requests are rejected. The owner policy is
common to all Grafana connections on the node; no
per-account grant is fabricated. Ask-mode writes can optionally return
an **inline approval proposal** for agents; its duration is configurable
15/30/60 minutes (one hour by default). Read calls never request inline
consent. The administrator can reset pending approvals by incrementing
the owner policy revision. This revokes one-time MCP challenges but does not
create a trusted user/session-scoped write lease.

Grafana's Hand-owned policy is authoritative; the previous Panel policy
row is removed by revision 0009. Follow the
[Grafana current schema and migration](../../services/hands/observability/grafana/README.md#current-policy-schema-and-migration).
Provider credential resolution is owner-local; obsolete Panel account and
audit rows are neither exposed nor retained in the final schema.

## SigNoz alert policy

SigNoz connection account editor grants rule changes and separate test
notification delivery per account. The persisted policy starts with no grants. Updates are
revision-checked; the authenticated owner-local policy endpoint
`/internal/owner-accounts/v1/signoz-policy` stores the current revision
and binds grants to the account ID and revision. The Hand reads its own
authoritative policy before mutations and fails closed if it is unavailable.
Telemetry and alert reads remain available.

## Core typing boundary

Gateway and both Control Panel applications are authoritative core services:
use explicit typed configuration, application ports, domain models and
validated request/response contracts. Keep native Rust format, Clippy and contract tests and strict TypeScript
checks mandatory; do not use untyped JSON or broad casts to bypass the
core contract. The aggregate gate validates native Rust/TypeScript tooling and
test fixtures; Briareus-owned Python validation has been retired. MCP Hand provider payloads may remain dynamic at the external
protocol boundary, with validation for control-plane identity and permissions.

## Active contracts

[UI README](../../services/control-panel/ui/README.md) · [API README](../../services/control-panel/api/README.md) · [OIDC](../oidc.md) · [MCP OAuth](../oauth-chatgpt.md) · [deployment](../operations/deployment.md).

Old `management.*` event names or migration preference keys may survive as **wire/storage compatibility**, not as a separate Management service.

## Transitional Gateway invocation audit reader (#594)

The Panel API is an authenticated **read client** for Gateway's private MCP
invocation journal via `GET /admin/api/calls/gateway`. The direct Gateway
reader requires the existing internal service credential and canonical private
host. Records, their storage, capacity and execution admission are owned by
Gateway. The legacy Panel Calls read/delete/SSE API routes and browser archive
are retired. The old Panel `public.invocations` and `management_config` tables are
removed by the transactional `0008_retire_panel_audit` schema migration;
their definitions persist solely in the immutable historical 0001 source
needed to validate upgrades. No Panel
audit reader, writer, retention worker, cleanup endpoint, realtime topic or
retention-settings UI remains active. No new runtime dependency is introduced into Gateway or
Hands; do not retain migration-only archives after verified cutover.
