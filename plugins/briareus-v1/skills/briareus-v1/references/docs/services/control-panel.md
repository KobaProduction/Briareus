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

The [mandatory runtime independence contract](../core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07) makes UI/API optional administration clients. Provider credentials and invocation-time policies are owned by their Hands; public invocation audit is owned by Gateway. The Panel API retains older administrative and historical data only for migration/compatibility pending final #594 acceptance. New code must not add an operational dependency on the panel. Keep administration authenticated and owner-scoped; use the owners' management contracts, not cross-owner database access.

Gateway forwards `/api/*` to Control Panel API and routes realtime and Browser Operator WebSockets. API obtains a verified identity from the private Gateway contract, checks node role and expiry, administers selected provider accounts through authenticated owner endpoints, reads Gateway-owned invocation audit, and retains its own administrative data. Revision `0008_retire_panel_audit` drops the old Panel invocation and logging tables after validating the exact previous schema; other administrative data and Gateway audit remain untouched.

The provider Hands are authoritative for migrated accounts, Git/GitLab/SigNoz runtime
policies, and Grafana tool policy. Server additionally owns terminal limits;
Playwright owns external-browser runtime policy and managed sessions. The Panel
is an administrative HTTP client of those owners; a Panel outage does not
authorize cached or default write permissions for their runtime operations.
Server is optional per node. On a node without a connected Server, the
legacy terminal configuration is shown only for compatibility; the settings
endpoint cannot write it as if the missing owner had accepted the change.
The API **defaults to PostgreSQL**, with SQLx and the native schema baseline. SQLite can be **explicitly selected for local/test** with its own migration path; it is not a silent fallback in production. Failed migrations must not silently drop or reset application tables. See [database and tests](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md).

API/Gateway read the shared `BRIAREUS_SERVICE_TOKEN` for private service communication. Gateway alone owns OIDC and provisioning. API obtains node and public-origin metadata from Gateway and has no provider configuration. A Hand obtains explicitly selected provider access from its encrypted owner-local PostgreSQL state; it neither calls the Panel to resolve credentials nor accesses the Panel legacy schema.

## Grafana tool policy

The Grafana connection account editor has a Permissions section that is a
client of the Grafana Hand's private management contract. The Hand owns durable policy in its own PostgreSQL schema,
including enabled categories, individual tool exclusions, write permission and
revision. The panel displays the full supported inventory and effective permitted-call
count; the Hand lists all supported tools when its policy is readable, but
independently rejects disallowed calls before reaching Grafana. Stale updates return HTTP 409. An older UI
omitting the exclusions cannot clear them. The owner policy is common to all Grafana connections on the node; no
per-account grant is fabricated.

The legacy panel policy row is a neutralized, write-fenced compatibility
reader after the owner migration; no new legacy storage revision is required.
Follow the [Grafana owner cutover contract](../../services/hands/observability/grafana/README.md#existing-policy-cutover).
Provider account resolution is owner-local. The historical Panel invocation
rows are no longer exposed through API, WebSocket, settings or background
retention; their database tables remain inert until the verified #594 schema
cutover. Temporary migration archives are deleted only after verification.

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
