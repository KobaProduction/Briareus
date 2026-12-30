# V1 runtime architecture

## Service ownership

Briareus V1 is a collection of independently deployed applications on one node network, not a monolithic MCP Bridge. Service-owned Compose directories define the current core services and optional MCP Hands; the source catalog is authoritative and must not be duplicated as a manually maintained count. Source presence is **not** a statement that all Hands run on every node.

Core services:

- **Control Panel UI** — static browser SPA under `/admin/*`, with Gateway-owned browser sessions.
- **Control Panel API** — `/api/*`, authenticated administration of owner-managed accounts/policies, snapshots, workspace administration and discovery views. It is not on the MCP execution path.
- **Gateway** — public HTTPS edge, MCP resource metadata, bearer authorization, routing and durable ownership of public MCP invocation audit.
- **Dependencies** — private PostgreSQL, Valkey and persistent Chromium containers.

Hands implement MCP capabilities (source control, files/jobs, browser, analysis, telemetry and infrastructure). Their per-resource details are in [Hands](../hands/README.md); public URLs follow each Hand's registered identity and [protected routes](https://github.com/KobaProduction/Briareus/blob/v1/shared/services/catalog), and the panel exposes actual connected endpoints. There is no Briareus-owned `engines/` directory, Engine service family, or public Engine identity. A native Hand may depend on an independently deployed upstream runtime (Serena, Java Ghidra, radare2); these separately managed upstream provider deployments are external dependencies, not Briareus service owners. See [ADR 0005](../decisions/0005-external-native-providers.md).

## Runtime independence from Control Panel

**Accepted V1 contract ([#594](https://github.com/KobaProduction/Briareus/issues/594), closed).** Control Panel UI and API are optional administration clients. Neither is required to start, discover, authenticate, authorize, execute or recover an already configured MCP capability. The contract applies to Gateway and every enabled Hand, including future Hands. Both panel applications may be absent from the deployment; their own administrative routes may then be unavailable, but this must not disable or degrade unrelated MCP operations.

The runtime dependency direction is:

- MCP clients -> Gateway -> selected Hand -> its owned provider, engine and storage.
- Gateway -> external identity authority and node discovery.
- Control Panel UI -> Control Panel API -> authenticated, owner-scoped management contracts.

A Hand owns domain state, credential resolution, runtime policies and
native execution/job evidence. The Gateway owns the public MCP ingress/egress
invocation audit (authenticated caller, selected Hand, bounded tool identity,
HTTP/MCP outcome). A native Hand retains its specialized job, worker, engine
and recovery journals; those are not replaced by Gateway audit. Hands export
OpenTelemetry metrics, traces and diagnostics directly to their configured
collector, independently of Control Panel API. Shared libraries provide
implementation, not a mandatory management runtime. Where persistent storage is required, the owner accesses its own schema/tables
through the node's shared PostgreSQL database or its explicitly owned storage.
Do not introduce a database server per Hand, a generic Management service or
unrestricted access to another owner's schema.
Keep schema/migration ownership, credentials and access grants explicit.
The panel administers the owners and reads their state; it is not the
required data path. Gateway remains the public identity/routing boundary.

The authoritative runtime policy must be available independently of the
panel, including current revocations. Panel removal must not be simulated
with indefinite cached permissions, disabled auditing or fail-open access.
Actual authorization/storage/provider outages retain their explicit,
fail-closed or owner-defined safe behavior. Audit collection/persistence
must be independent of administration availability, with bounded resources
and explicit delivery/overload semantics; neither silent loss nor an
unbounded buffer is acceptable.

Provider Hands resolve accounts and runtime policies from their own schemas
in the node's shared PostgreSQL database. Gateway writes its durable invocation
journal; the Panel reads it as an administration client. The accepted #594
scope stopped both Panel applications on Tambov while Gateway and configured
Hands remained healthy; selected authenticated MCP operations continued to
work. A physical host cold-start and the extended-outage/revocation matrix were
outside that acceptance scope. See [ADR 0004](../decisions/0004-v1-runtime-independence.md)
and [validation boundaries](../operations/testing.md). Administrative API
rolling availability is tracked separately in [#588](https://github.com/KobaProduction/Briareus/issues/588).

## Interactive administration and owner events

**Binding V1 UI/runtime contract:** the Control Panel is an automatically updating
observer/administrator, not a polling console. Operational state updates are
delivered to authenticated browser clients through the **existing Gateway-proxied
`/api/realtime` WebSocket**, with topic subscription acknowledgements, snapshot
on subscription/reconnect, bounded fanout and explicit stale/unavailable states.
Do not add per-row, per-card, per-Hand or per-browser-tab periodic HTTP polling
or redundant **Refresh** buttons for live measurements. Local timers may update
relative-time labels without reading the server. An explicit one-time operation
(such as loading older history, a failed-connection recovery action or a
user-requested mutation) is not automatic refresh polling.

The authoritative owner (Gateway for public MCP ingress/completion and Hands
for domain operations) writes durable state **before** emitting a bounded
change notification. The desired event backbone is owner → Valkey (when
available) → authenticated Control Panel API event bridge → Gateway WebSocket
relay → browser, or an equivalently authorized Gateway event surface. No MCP
execution, audit persistence, authorization or Hand availability may depend on
a subscriber or on either Control Panel application; event publication and
reconciliation must have explicit loss/backpressure semantics. The Panel must
not write another owner's data or reach Hands through ad-hoc browser sockets.
When an owner has not yet exposed push notifications, the Panel API may perform
**one bounded node-wide reconciliation read at a documented interval** and
broadcast its changed snapshot to all subscribers; this is a bounded
server-side reconciliation fallback, **not** per-view polling or a new runtime
execution dependency. Missing events and reconnects require authoritative
snapshot repair; no stale UI state may be silently portrayed as synchronized.

For current Gateway-owned MCP activity, each Control Panel API follows the
Gateway journal with one outstanding change read per node. The read wakes
on tool identification or completion, with a four-second recovery timeout.
Changed latest-100 snapshots reach subscribers over the authenticated WebSocket.
An unavailable owner produces an explicit unavailable event. Filtered and
older pages use bounded server queries. An open call follows its own ID even
outside the snapshot. Payloads travel only through the protected single-call
endpoint. `gateway.calls` is authoritative
for public MCP activity. Counts in the operator tool history include only recognized `tools/call`
admissions, not protocol initialization or discovery traffic. The raw
Gateway audit retains all transport admissions. Unverifiable MCP outcomes
remain explicit **audit errors**, never presumed tool success. Journal capacity
and byte counts belong in owner diagnostics, not routine Dashboard KPIs.

This section owns the cross-service rule. Owner UI details live in
[Control Panel UI](../../services/control-panel/ui/README.md) and the
Gateway audit ownership in [Gateway](../../services/gateway/README.md).

## Trust and routing

Clients authenticate with the **external OIDC provider**. Gateway alone validates access-token issuer, audience, lifetime, node role and signatures; explicitly configured token introspection is an alternative. API uses the authenticated private identity contract. Gateway also owns browser OAuth and node-role provisioning. Gateway publishes the resource metadata and routes independently to available Hands. There is no local user/password authority, local OAuth issuer, standalone Management service, root aggregate `/mcp`, separate Files MCP, Terminal MCP, Curl MCP, or Chrome DevTools MCP.

The shared Valkey holds discovery leases and bounded caches, **not user authorization authority**. Provider Hands resolve selected credentials and policies from their separate schemas in the node's shared PostgreSQL database, not through the Panel API. Panel removal must not produce stale cached grants or fail-open access. A Hand being registered, connected, enabled and callable are distinct states. Missing optional Hands must not prevent healthy providers from serving callers.

## Persistence and failure isolation

Provider Hands own provider account state, encrypted credentials and runtime
policies in their separate schemas in the node's shared PostgreSQL database.
Gateway owns the durable public MCP invocation journal. Control Panel API owns
its administrative snapshots and schema metadata; it administers Hand-owned
state through authenticated private APIs and does not query Hand schemas.
Skills Manager owns its current registry in the `skills_manager` schema of the
same node database. Production defaults to PostgreSQL; **SQLite is an explicit
lightweight local/test backend**, never an implicit production fallback or
data migration mechanism. See [API database tests](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md). Server and authorized consumers share the configured persistent workspace; Chromium's browser profile and transfer storage are separately owned. Ghidra native project data is external and does not become a shared Files directory.

Deployments have independent builds, locks, Watch Paths and image lifecycles. Rebuilding a Hand should not select the Dependencies application. Coolify's live network, persistent volumes, variables, saved Watch Paths and rollout state remain separate from source declarations.

## Identity and versioning

`BRIAREUS_NODE_ID` selects the external identity-provider role for one V1 installation; users require that assignment. Multiple deployed V1 installations remain independently administered. Optional future multi-Node/Project management ideas are listed separately in [product direction](product-direction.md); they are not current runtime requirements. See [OIDC](../oidc.md), [MCP OAuth](../oauth-chatgpt.md) and [deployment](../operations/deployment.md).

V2 is a retired experimental prototype. Its implementation and source architecture are not maintained or deployed; only selected product ideas are retained as optional future directions for V1.
