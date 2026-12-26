# Briareus V1 Control Panel API

**Local interface development:** the optional `local-ui-dev` feature builds a separate loopback-only Rust executable with the real administrative router, isolated SQLite and synthetic identity/Grafana policy. It is never included in normal production builds. The rig now supplies bounded
synthetic Gateway call history, private actor attribution and filtered details
through loopback-only Gateway endpoints. The normal API reader and WebSocket
reconciliation publish them to the complete local `App.vue` shell; the
fixture never alters a production Gateway journal. It provides 132 paginated
synthetic calls and authenticated local-only actions for completion/outage
reconciliation. See [local UI workflow](../../../docs/operations/local-ui-development.md); never use the fixture with production credentials or interpret it as OIDC acceptance.

Native Rust API for account administration, owner policy management,
cached snapshots and authenticated HTTP/realtime contracts. Gateway owns
public MCP invocation audit, including durability and history. PostgreSQL provider account and Git/SigNoz policy administration are
delegated to the five owner Hands through fixed private typed clients.
SQLite local fixtures and active administration tables are Panel-owned through SQLx and the versioned
[native schema](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/migrations/README.md). No Python implementation runtime is used by this Rust API.

## Source boundaries

The API is an **optional administrator**, not a runtime dependency of Gateway
or any Hand. Modules follow their actual owner and use-case boundaries rather
than an artificial uniform directory hierarchy:

| Boundary | Source modules | Responsibility |
| --- | --- | --- |
| HTTP/WebSocket presentation | **admin.rs**, **admin/**, **admin_hands/**, **skills/routes.rs**, **realtime.rs** | Authenticate Gateway principals, validate requests, dispatch fixed owner operations and project results. |
| Application orchestration | **admin/account_management.rs**, **runtime_reconciliation.rs**, **snapshots.rs**, **frontend_telemetry.rs** | Coordinate owner decisions, stale/unavailable snapshots, bounded delivery and change notifications without owning runtime enforcement. |
| Account/policy rules | **accounts.rs**, **policies.rs**, **provider_verify/diagnostics.rs**, **provider_verify/identity.rs**, **provider_verify/projection.rs**, **wire.rs** | Validate account identities, credentials, revisions, provider errors, Git identity previews and wire invariants. Persistence-specific code remains scoped to this crate. |
| Infrastructure adapters | **private_http.rs**, **provider_verify/transport.rs**, owner HTTP clients, **database.rs**, **migrations/**, **events/valkey.rs**, **files.rs** | Use fixed authenticated private endpoints, bounded responses, SQLx, Valkey and confined filesystem operations. No retry after an ambiguous mutation. |
| Composition and fixtures | **runtime.rs**, **main.rs**, **local_ui_dev.rs**, **acceptance.rs**, **tests/native/** | Wire dependencies and validate isolated SQLite/PostgreSQL and real-process contracts. |

Private transport owns credentials, redirect policy, deadlines and bounded body
reads. The consuming owner adapter retains its status mapping, typed payload,
revision checks and semantic operation names. Gateway alone verifies human
identity and owns public MCP invocation audit; Hands own runtime credentials
and policies. The Panel must neither query another owner's schema nor become
an MCP execution dependency.

The [Skills Manager Hand](../../hands/skills-manager/README.md) stores only
current validated GitHub library contents in its own PostgreSQL schema. The
Panel API is a typed proxy for source registration/import, current-content
sync, source/package/skill enablement, read-only views, signed webhook settings
and an independent per-source polling interval. The Panel owns no Skills
registry, editor, revision, policy or delegated-grant state. Verified Gateway
browser sessions and node roles protect all administration requests.

Gateway is the sole OIDC authority. API has no OIDC configuration, verifier,
provider token exchange or provisioning credential. It uses the authenticated
private Gateway identity contract and checks node, role and expiry before
protected operations. GitHub App authentication for selected integrations
remains a separate provider-specific responsibility.
Provider account verification in owner mode is performed by the selected Hand
using its own stored credential; candidate verification uses only credentials
submitted with that candidate. Neither path returns secrets to the Panel.
Account candidate verification and persisted updates require a new credential
when the auth type or GitHub App ID changes; an unchanged auth identity may
retain its encrypted credential when the replacement field is blank.

Each GitHub/GitLab account owns an optional `commit_identity` pair (name and
email). Both empty means that account's provider-derived identity. A complete
pair overrides local author/committer metadata without changing credentials.
Account update and candidate verification preserve omitted pairs from older
clients; explicitly empty fields reset to automatic. Internal Git policy reads
with `include_commit_identity=true&account_id=<selector>` return the pair
bound to the resolved immutable account ID. The former provider-wide fields
are retained only for old Hands during rollout; revision 0005 copies any
configured legacy pair to existing accounts once, not to new accounts. Candidate and persisted account
verification return `default_commit_identity` for GitHub/GitLab as a complete
provider-derived pair or null. It previews automatic local Git metadata and is
not a persisted override. GitHub App verification resolves the authenticated
App slug/name and looks up the exact bot user on the fixed public GitHub API
without forwarding the JWT; user-token and GitLab previews follow the local
Git identity selection rules. Missing preview metadata does not invalidate a
successful credential check, and no fabricated email is returned. Account verification
failures return a stable `provider_*` error code and observed `provider_status`
when available. Provider 401/403 remain distinct from panel-session failures;
expired/revoked tokens are distinguished only on explicit provider evidence.
The verifier classifies TLS, timeout, network, redirect, rate limit, invalid
key/CA and response failures without exposing provider bodies or credentials.
Both saved and candidate checks use the bounded verification semaphore/deadline.
GitLab CI job credentials use GET /api/v4/job and a bounded job identity, not
/user or commit metadata; default_commit_identity is null. See the [credential
matrix](../../../docs/hands/source-control.md#credential-types-and-actual-authority).

External clients can supply an access bearer; Gateway converts browser session
context into a private ticket. API WebSockets receive a verified bearer/ticket
from Gateway and preserve the `briareus.v1` protocol. Machine-only internal
routes use `BRIAREUS_SERVICE_TOKEN`. Start Gateway before API.
See [OIDC](../../../docs/oidc.md).

Deploy this owner with its service-owned generic or generated Coolify Compose
on the common node network. Preserve the existing PostgreSQL data and
encryption key. Review the baseline adoption and rollback procedure before
switching the existing service. See [validation](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md).

SigNoz alert mutations use a database-owned, revision-checked per-account
policy. The private service-token route binds grants to the current account
revision; missing or changed accounts cannot retain a previous grant.
Rule writes and test notification delivery are separately authorized and
initially disabled.

Gateway is the sole owner of public MCP invocation audit. The Panel API is a
read-only administration client for that journal and administers provider
accounts/policies through authenticated private Hand contracts. It does not
own or resolve provider credentials for MCP execution.

Realtime fanout is bounded. If a WebSocket receiver falls behind its event
queue, close it with 1013 rather than silently dropping events. Fresh
authorized Gateway Calls subscriptions receive the cached node-wide Gateway
snapshot; no Panel audit SSE, delete or clearing topic remains.

Frontend telemetry enters through the authenticated Gateway mutation route
`POST /api/telemetry`. The API independently requires a verified principal,
node access and the exact public Origin before admitting events. At most 100
events per batch and a 128 KiB HTTP body are accepted. The API projects events
onto known categories and bounded fields, then sends bounded OTLP/HTTP
protobuf log batches to the shared `OTEL_ENDPOINT` (`/v1/logs`) using the
server-owned `OTEL_BEARER_TOKEN`. No additional endpoint or credential is
needed; the retired frontend JSON-forwarder variables are not consumed.
Events use the `briareus.frontend` instrumentation scope and `frontend.*`
attributes under the API resource identity. The browser never receives these
credentials. Empty `OTEL_ENDPOINT` disables forwarding. Acknowledgements
report admission, forwarding configuration and aggregate queue counters, not
per-event delivery. Full collector acknowledgements increment the forwarded
batch counter; failed, partial or ambiguous outcomes are not replayed.

Valkey realtime commands and policy-cache operations reuse a bounded
multiplexed connection with a one-second total command deadline and at most
64 admitted exchanges. The dedicated Pub/Sub connection detects silent loss
with a ten-second heartbeat and two-second response deadline. Reconnects do
not replay publications with ambiguous outcomes. Local event delivery and
PostgreSQL/SQLite persistence remain independent of Valkey availability.
Transport outage/recovery diagnostics use bounded OTLP attributes and stderr;
sustained failures warn after 15 seconds, with reminders no more often than
every 300 seconds.

The authenticated Skills Manager proxy handles JSON source import, visibility,
webhook configuration and active content reads. It has no ZIP download route.

## Server-owned SSD cache administration (#598)

Authenticated `GET /admin/api/terminal/build-cache` reads the Server native
managed Cargo ownership inventory; `GET /admin/api/terminal/build-cache/prune`
performs only a safe dry-run. A separately authorized and confirmed
`POST /admin/api/terminal/build-cache/prune` applies one bounded native
orphan-only cleanup pass through explicit Server MCP operations. There is no
arbitrary shell input, no deletion of active project builds or package stores,
and no Panel-owned cache inventory. A disconnected Server fails closed.

## Playwright-owned session changes and global creation admission

Playwright Hand owns its PostgreSQL-backed global agent-session creation policy
and five-minute UTC deadline; Panel forwards authenticated admission updates
and session reads/edits/deletes. New sessions are created by agents through
MCP, not a Panel admin endpoint. The Hand publishes bounded event invalidations
on its Valkey channel. Panel API independently subscribes, validates fields
and relays topic `browser.sessions` into the existing authorized realtime
WebSocket through Gateway. A reconnect emits a reconcile event: state is read
authoritatively from the Hand and not inferred from ephemeral event history.
Panel remains optional for Hand operation.

## Focused Dashboard workspace reader (#598)

`GET /admin/api/dashboard/workspace` returns only the cached Server Workspace
statistics and their freshness metadata. It avoids account, legacy audit and
Ghidra snapshot dependencies, The previous aggregate `/admin/api/dashboard` remains available for accounts,
Workspace and Ghidra summaries but no longer exposes a misleading Panel-
owned historical `calls` statistic.

## Appium dynamic profile administration (#558)

`GET/PUT /admin/api/appium/profiles` and
`POST /admin/api/appium/profiles/verify` are verified Gateway browser-session
administration endpoints. The API forwards bounded requests to the fixed,
private Appium Hand management routes, using the existing
`BRIAREUS_SERVICE_TOKEN` rather than a new Appium-specific secret. The
verification route runs a real Hand-owned W3C create/UI/delete check; only
a short-lived proof for the exact candidate/revision authorizes a changed
profile in PUT. Unknown remote cleanup remains fenced by the Hand. The API
owns no Appium tables, device leases or WebDriver sessions. On confirmed
updates it emits `appium.profiles.updated` over the existing authenticated
`management.events` topic; the UI reconciles authoritative revisions without
manual refresh. A missing Hand/database fails explicitly, not via a Panel
fallback. Public MCP agents cannot edit this registry.

Appium availability is projected by one bounded **node-wide API worker**
every 60 seconds, independently of open browser tabs. The worker performs a
single protected owner-registry read and deduplicated short-timeout status
checks per distinct approved Appium Server (at most 32 concurrent checks).
It publishes revisioned `appium.health` snapshots through the existing
authenticated Gateway-proxied realtime topic, with explicit unavailable
signals. The initial subscription receives the latest cached event without
per-subscriber probes. Failed checks are **unknown**, not asserted offline,
and the projection contains only profile ID, boolean/null readiness and
revision/time metadata; private URLs, UDIDs and credentials do not enter
the broadcast. This is read-only and does not open or close WebDriver
sessions. Appium Hand operation remains independent of Control Panel.

## Shared live Gateway audit snapshots (#598)

The Panel API is a read client of Gateway's protected latest-100 **tool-call**
audit projection; transport-only MCP requests remain in the private raw audit. One bounded read per node every five seconds is coalesced and
published as `gateway.calls` snapshots on the existing authenticated realtime
WebSocket (through the public Gateway relay). All subscribers observe the same
node-wide event; initial subscription/reconnect uses the API event cache,
**not** an additional per-tab Gateway request. Loss of the audit reader emits
an explicit unavailable event while preserving the previous snapshot; the
Gateway still executes and journals without the Panel running. Individual
HTTP GETs are reserved for explicit older-history pagination. This is the
bounded interim reconciliation mode of the [binding interactive administration
rule](../../../docs/core/runtime.md#interactive-administration-and-owner-events).

## Gateway-owned MCP audit reader

The API exposes authenticated, read-only Gateway journal views under
`/admin/api/calls/gateway`. It delegates to Gateway's private service-token
endpoint, validates bounded owner responses and returns them with the same
admin identity and `no-store` protections as other administration routes.
The recent-history view uses Gateway's cursor-paginated retained journal and
cumulative `total_calls`; it does not expose client IDs, subjects, request
arguments or response bodies. Cursor offsets refer to complete NDJSON lines.
The API does not write, delete or retain Gateway audit records and does not
make MCP execution depend on this read. Interrupted `started` events remain
explicitly unknown rather than being presumed successful.

### Ghidra program administration

`admin_hands/analysis_workbench.rs` exposes fixed, owner-scoped program reads
(metadata, regions, functions, imports, exports, bookmarks, globals,
pseudo-C, signature, variables) and writes (label, function rename,
prototype, variable rename/type, save, open). Each call selects an exact
project and program and delegates to Analyzer-G; vocabulary-dependent
family/operation names are selected using its owner diagnostics mode.
No native project data is persisted by the Panel. The integration fixture
covers successful routing in both vocabulary modes and invalid input; it
is not evidence of live Ghidra write/readback or authorization acceptance.

### Hand guidance administration

`GET|PUT /api/guidance/{hand}` is the authenticated, catalog-scoped Panel proxy
for each Hand’s private guidance API, including `/base` prompt writes and `/settings` shared-budget reads/writes. The Hand owns
the schema, shared Base prompts, packaged guide, tool selection and personal User data; the Panel forwards a verified user key,
not browser-supplied identity. The Panel is not required for MCP `get_help`.

`GET /api/guidance/{hand}/tools` includes the live catalog and retired entries
for the shared layer and the signed-in user. To remove an obsolete layer, use
`DELETE /api/guidance/{hand}/tools?target={encoded_key}&base=false` for personal
entries or `base=true` for shared entries. The Hand rechecks the catalog and
rejects active targets and the Hand-wide profile.
