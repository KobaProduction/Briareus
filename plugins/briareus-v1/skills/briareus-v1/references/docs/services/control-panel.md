# Control Panel — UI and API

**Owners:** `services/control-panel/ui` and `services/control-panel/api`. These are independent applications, not one Management runtime.

## UI

Operational dashboards must follow the
[interactive event-delivery rule](../core/runtime.md#interactive-administration-and-owner-events):
owner-backed snapshots over the authenticated Gateway-proxied WebSocket,
no per-view MCP polling or redundant Refresh controls. An optional Panel outage
cannot affect Gateway/Hand execution.

The static Vue SPA is served at `/admin/*` through Gateway. It consumes the Gateway-owned browser session, keeps only the session view and request nonce in memory, and never holds provider tokens or OAuth transactions. UI preferences and telemetry have separate non-authoritative storage rules.

## API

The accepted [runtime independence contract](../core/runtime.md#runtime-independence-from-control-panel) makes UI/API optional administration clients. Provider credentials and invocation-time policies are owned by their Hands; public invocation audit is owned by Gateway. The Panel API owns its administrative snapshots and schema metadata. Provider
accounts/policies remain with their Hands, and public MCP invocation audit
remains with Gateway. New code must not add an operational dependency on the panel. Keep administration authenticated and owner-scoped; use the owners' management contracts, not cross-owner database access.

Gateway forwards `/api/*` to Control Panel API and routes realtime and Browser Operator WebSockets. API obtains a verified identity from the private Gateway contract, checks node role and expiry, administers selected provider accounts through authenticated Hand endpoints, reads Gateway-owned invocation audit, and retains its own administrative data.

The provider Hands are authoritative for migrated accounts, Git/GitLab/SigNoz runtime
policies, and Grafana tool policy. Server additionally owns terminal limits;
Playwright owns external-browser runtime policy and managed sessions. The Panel
is an administrative HTTP client of those owners; a Panel outage does not
authorize cached or default write permissions for their runtime operations.
Server is optional per node. When it is unavailable the Panel reports
terminal settings as unavailable rather than displaying or modifying an
obsolete Panel policy row.
The API **defaults to PostgreSQL**, with SQLx and the native schema baseline. SQLite can be **explicitly selected for local/test** with its own migration path; it is not a silent fallback in production. Failed migrations must not silently drop or reset application tables. See [database and tests](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md).

API/Gateway read the shared `BRIAREUS_SERVICE_TOKEN` for private service communication. Gateway alone owns OIDC and provisioning. API obtains node and public-origin metadata from Gateway and has no provider configuration. A provider Hand resolves the selected account from its own schema in the node's shared PostgreSQL database; it neither calls the Panel to resolve credentials nor accesses another Hand's schema.

## Grafana tool policy

The Grafana connection account editor has a Permissions section that is a
client of the Grafana Hand's private management contract. The Hand owns durable policy in its schema in the node's shared PostgreSQL database,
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

Grafana's Hand-owned policy is authoritative. Follow the
[Grafana current schema and migration](../../services/hands/observability/grafana/README.md#current-policy-schema-and-migration).
Provider credential resolution uses each Hand's own schema in the node's
shared PostgreSQL database; obsolete Panel account and audit rows are not
runtime authority.

## SigNoz alert policy

SigNoz connection account editor grants rule changes and separate test
notification delivery per account. The persisted policy starts with no grants. Updates are
revision-checked; the authenticated Hand-owned private policy endpoint
`/internal/owner-accounts/v1/signoz-policy` stores the current revision
and binds grants to the account ID and revision. The Hand reads its own
authoritative policy before mutations and fails closed if it is unavailable.
Telemetry and alert reads remain available.

## Core typing boundary

Gateway and both Control Panel applications are authoritative core services:
use explicit typed configuration, application ports, domain models and
validated request/response contracts. Keep native Rust format, Clippy and contract tests and strict TypeScript
checks mandatory; do not use untyped JSON or broad casts to bypass the
core contract. The aggregate gate validates native Rust backend tooling, TypeScript UI tooling
and their contract tests. MCP Hand provider payloads may remain dynamic at the external
protocol boundary, with validation for control-plane identity and permissions.

## Active contracts

[UI README](../../services/control-panel/ui/README.md) · [API README](../../services/control-panel/api/README.md) · [OIDC](../oidc.md) · [MCP OAuth](../oauth-chatgpt.md) · [deployment](../operations/deployment.md).

Keep current event names and typed owner contracts; do not introduce a separate Management service.

## Gateway invocation audit reader

The Panel API is an authenticated **read client** for Gateway's private MCP
invocation journal via `GET /admin/api/calls/gateway`. The direct Gateway
reader requires the existing internal service credential and canonical private
host. Records, their storage, capacity and execution admission are owned by
Gateway. The Panel API is a read-only administration client for this journal. It does
not create, mutate, retain or delete public invocation records. No runtime
dependency on the Panel is introduced into Gateway or Hands.

In the full **MCP Calls** table, click a row or press Enter or Space to see its
tool, transport outcome and duration. Operators can inspect every call on a node
they are authorized to administer, regardless of which account initiated it.
The optional **Called by** column is off by default. Turning it on loads only
technical account labels, not call bodies. A recorded label also appears in the
detail card. It identifies an authenticated account on that node, not necessarily
a person. Older entries without a label are never guessed from raw identity fields.

The recent list and event stream contain no bodies. Opening a row separately
requests its short-lived, filtered request and response JSON if recording was
enabled on that node. The UI distinguishes omitted or not-recorded content from
a JSON null and from a failed read. It never substitutes a current tool schema
for a signature at call time or reconstructs missing history.
