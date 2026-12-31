# Briareus V1 Gateway

The sole deployable public Gateway for V1 is native Rust.
Gateway-owned identity and native transport are deployed on both production nodes. Use the matching Control Panel UI/API. See [machine authentication](../../docs/oidc.md#machine-authentication-and-deployment).

## Architecture and typing

The process entrypoint delegates to the composition root (`bootstrap.rs`).
`config.rs` is the only process configuration reader: it validates launch mode,
canonical origin, external identity settings, private identity, discovery and
transport limits before constructing adapters. Cross-field deployment checks
operate on parsed configuration owned by each subsystem, not another environment
parser. Credentials never participate in debug or serialized configuration output.

- `domain/`: validated values, independent of HTTP and provider SDKs.
- `application/`: one-use browser authorization transactions, bounded session
  storage, refresh and revocation, and MCP principal/session lifetime. Browser
  authorization and token operations are explicit typed provider ports; application
  outcomes are closed enums, not formatted provider error strings.
- `infrastructure/`: OIDC SDK and provider provisioning, discovery, private HTTP transport
  connections.
- `presentation/`: typed HTTP/identity DTOs, cookie and WebSocket admission,
  HTTP status/redirect mapping, reverse proxy, streaming HTTP relay and transport
  session ownership. Browser session transitions are delegated to application;
  the HTTP adapter does not own the provider SDK or session store.

Gateway reads [protected routes](https://github.com/KobaProduction/Briareus/blob/v1/shared/services/catalog/README.md) for established identities.
New Hands announce themselves in Valkey. The next request after a five-second snapshot expires
refreshes the directory. A live lease and a matching readiness probe are required to relay calls.
A new Hand cannot override a protected identity or resurrect a retired route.
Inner layers do not import concrete HTTP/provider adapters. The Gateway and
Control Panel use explicit typed configuration, domain models, ports and wire
contracts. Arbitrary external MCP tool schemas and result payloads remain opaque HTTP
bytes at the Gateway boundary; they do not justify weakening core contracts.

## Runtime implementation

- HTTP reverse proxies for `/admin/*` (UI) and `/api/*` (Control Panel API),
  preserving body, query, auth headers, cookies, streaming, redirects and
  forwarded headers. Separate `Set-Cookie` fields are preserved.
- Exact external OIDC resource metadata for registered/discovered MCP paths;
  JWT verification for all seven supported asymmetric algorithms via shared Rust
  OIDC, signature, issuer, audience,
  expiry, client identity and node role, including both list and organization
  grants. Optional RFC 7662 opaque-token introspection uses a 5-minute issuer
  metadata cache and bounded SHA-256-keyed 30-second principal cache.
  Concurrent cache misses for the same token share one bounded issuer exchange;
  distinct tokens remain independent. Cache lifetime and expiry checks are unchanged.
  Introspection authenticates with an RS256, 60-second, unique RFC 7523
  client assertion from the protected ZITADEL application key JSON
  `MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL`. The endpoint must share the issuer
  origin; no Basic-auth fallback or redirects.
- Dynamic node-scoped Valkey discovery, private readiness probe with strict
  service/environment match, 5-second membership snapshot, no stale availability on
  discovery failure. Each membership or inventory read has a two-second total
  deadline; inventory GETs are pipelined on the SCAN connection. Each requested
  Hand has one readiness probe per snapshot;
  unrelated Hands are not probed on its request path. Public OAuth resource
  metadata does not require a readiness probe. The readiness response is capped at 4096 bytes while
  streaming, including responses without Content-Length. No database or
  local identity issuer inside Gateway.
- Streaming HTTP relay for each discovered Hand: POST, GET and DELETE,
  original request/response body, query and MCP transport headers. No MCP SDK,
  Gateway-generated initialize, result rewriting or backend MCP session pool.
  The Hand owns protocol negotiation and sessions. Gateway authenticates each
  request and binds upstream session IDs to the verified subject and OAuth
  client independently of bearer rotation. There are at most 128 recorded
  sessions per Hand (30-minute idle expiry), 1024 Hand records, and 512 active
  exchanges across Gateway. Successful DELETE releases capacity. Duplicate
  session headers, foreign session IDs and conflicting upstream IDs are denied.
  Backend URL/identity changes invalidate bindings; a backend 404 drops its
  binding, without replay. Public Bearer, cookies, client-supplied identity and
  Origin are not forwarded; the private request uses the upstream Host.
  For Analyzer-G, POST carries a short-lived internal guidance assertion
  derived from the verified subject and bound to the
  environment, target Hand and service token. The relay discards caller-provided
  assertions. No bearer, raw subject or prompt text is added to the transport
  headers. See [Analyzer-G guidance](../hands/analysis-g/README.md#project-and-personal-guidance).
  For Skills Manager permissions see the
  [Skills Manager authorization contract](../hands/skills-manager/README.md#delegated-administration-591).
  Redirects are rejected, not followed. Streaming honors backpressure and the
  admitting token's expiry. Gateway does not retrieve a global tool-call
  timeout or depend on the Control Panel API for MCP relay admission.
  Hands own execution deadlines. GET/DELETE response headers retain a
  30-second ceiling; connection establishment remains bounded.
- Browser realtime, operator and CDP WebSocket relays with exact Origin,
  `briareus.v1` plus a session-bound nonce or external bearer subprotocol,
  private Control Panel forwarding, text/binary messages, bounded payload
  size and expiry/revocation-triggered close. Connect and frame writes are
  interruptible by authority expiry/revocation; connect is limited to 10 seconds,
  a write to 5 seconds and a close attempt to 250 ms. Authority is rechecked
  on write wakeups and at 100 ms intervals. If a blocked write is canceled,
  both transports are dropped without retrying or flushing a partial frame;
  a graceful close code is best-effort in that case.

The runtime contracts exercise the native Gateway using isolated Hand, HTTP,
Valkey and OIDC issuer fixtures. Assertions check the current public/private
HTTP, identity, MCP and streaming contracts directly. No real account tokens or
production services are accessed. Rust tests and Clippy run without Docker.

For the Ghidra project workbench, the Gateway allows 190 seconds for API
response headers on the enumerated editor reads, program writes and project
open/release operations, as well as worker enablement, heap updates and hard
stops that may need to flush pending changes. This includes the API's 180-second
Hand timeout and a margin for the response. Reading project details allows
550 seconds for three sequential Hand calls to inspect the session, list
files and list open programs. Other project routes keep their normal limit.

## Observability

Gateway uses the shared native OTLP/HTTP exporters with the existing
`OTEL_ENDPOINT`, `OTEL_BEARER_TOKEN`, `OTEL_NAMESPACE` and optional
`OTEL_METRIC_EXPORT_INTERVAL_MS`. Its service name is `briareus-gateway`.
HTTP admission counters, error/rejection counts, response-header duration and
sanitized spans are recorded by bounded route category and HTTP status; these
are not MCP tool completion or WebSocket lifetime metrics. MCP admission spans
include bounded discovery, authorization and relay phase timings; relay includes
the Hand's response preparation, not just network proxy overhead. For server errors,
logs and spans also carry a bounded `gateway.failure` category: `proxy_connect`,
`proxy_timeout`, `proxy_transport`, `proxy_response_build`, `upstream_http`,
or `unclassified`. Known MCP discovery failures carry separate bounded
`discovery_*` categories for registry unavailability, missing lease, probe
connect/timeout/transport/HTTP/invalid response, identity mismatch, not ready,
expired snapshot and unavailable probe capacity. Local MCP admission failures
use distinct `mcp_*` capacity, session and boundary categories; upstream HTTP
errors retain their status and body and use `upstream_http`. These categories
distinguish the failed boundary, not the underlying cause of a DNS failure or
host restart. They do not change discovery admission, authorization, retries,
or the public error response. No request paths, credentials, raw provider
errors or session IDs are logged. Health probes are excluded as standalone
requests. Exporters are disabled when no endpoint is configured.

OIDC startup diagnostics begin before verifier/client discovery and node-role
provisioning. Runtime token verification records ERROR only for provider,
discovery, introspection and server-credential failures; malformed, expired or
unauthorized bearer tokens remain ordinary rejections and do not generate
infrastructure errors. Browser callback and session refresh/ticket failures
use bounded reason codes, with caller denials at WARNING and provider or
verification failures at ERROR. No raw tokens, claims, provider responses,
credentials, user identifiers or request URLs are exported.

## ClickHouse MCP Calls projection

With `CLICKHOUSE_PASSWORD`, Gateway sends versions of a call to
`briareus_history.mcp_call_events` on the private ClickHouse service. The
local journal owns admission, execution state and terminal metadata. The
asynchronous writer checkpoints `clickhouse.cursor` after a successful insert.
It wakes on tool identification and completion. Readers use `FINAL` with
the node, journal offset and admission time. Deploy the updated ClickHouse
schema and column grants before upgrading Gateway.

## Deployment acceptance

Deploy only the catalog-owned Gateway. Confirm the saved Coolify source,
parser, Watch Paths, existing credentials and single private alias/public
route. Verify readiness, source revision, real authenticated MCP calls and
the existing panel/browser identity paths on one node before updating the
other. Retain the previous verified Rust image and effective configuration
until the replacement is accepted. Extended protocol, telemetry, load and
browser OAuth renewal coverage remain distinct from deployment acceptance.

## Local test commands (from repository root)

```sh
cargo fmt --check --manifest-path services/gateway/Cargo.toml
cargo test --locked --manifest-path services/gateway/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/gateway/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/gateway/Cargo.toml
cargo test --locked --manifest-path services/gateway/Cargo.toml --test native_mcp_sessions
cargo test --locked --manifest-path services/gateway/Cargo.toml --test native_oidc_contracts
cargo test --locked --manifest-path services/gateway/Cargo.toml --test native_websocket
cargo build --locked --manifest-path services/hands/svc/gitlab/Cargo.toml
```

`cargo test` also runs `tests/native_runtime_packaging.rs`, covering Compose and
Docker inputs, Rust layer isolation, and fail-closed process startup in native Rust
without Python, Docker or production identity credentials.
`tests/native_http_proxy.rs` verifies forwarded HTTP headers, cookies, redirects,
request bodies, health identity and unauthorized MCP admission using a loopback
Axum fixture.
`tests/native_telemetry.rs` verifies the OTLP protobuf trace, metrics and logs
against an isolated Rust HTTP collector, rejecting private caller/token leakage,
checking distinct proxy failure categories and refusing collector redirects.
`tests/native_oidc_contracts.rs` executes the real Gateway and synthetic, independently
signed RS256/384/512, ES256/384/512 and EdDSA issuers. It checks private
identity proof projection, internal service-token admission, protected-resource
metadata and challenges, both node-role encodings, claim and signature
rejections, ES512 JWK policy, duplicate key IDs and live key rotation. This
replaces the retired Python OIDC/ASGI signal-isolation fixtures; the dedicated
Gateway CI requires Rustfmt, Clippy and the native executable tests;
the cross-service integration runner is also native Rust.
`tests/native_control_panel_runtime.rs` verifies the actual Gateway and API binaries
with a disposable SQLite database and synthetic external OIDC: independent
Gateway/API restarts, persisted identity authority, browser Code + PKCE,
one-use callback, refresh, CSRF, realtime WebSocket and logout. The test is
explicitly invoked only after both native binaries are built by the aggregate
quality gate and dedicated Gateway CI; ordinary owner Cargo tests do not
implicitly assume another owner's executable. It replaces the cross-service
Python Gateway runtime suite and its two dedicated Python issuer fixtures.
`tests/native_introspection.rs` verifies RFC 7662 opaque bearer authorization
through the running Gateway against a synthetic issuer and MCP Hand. It
cryptographically verifies each short-lived RFC 7523 machine assertion,
single-flight concurrency and positive caching; both list and organization
role policies reject incorrect issuer, audience, role, time and client claims.
Disposable keys, HTTP servers and audit files are local to the test process.
`src/presentation/mcp/tests.rs` also exercises two independent Hands and two
MCP protocol revisions, transparent tools/resources/prompts JSON-RPC results,
48 concurrent tool calls across six sessions, the 128-session/Hand limit,
owner isolation and token renewal, no replay after interrupted initialization
or an ambiguous business HTTP 404, and expiry-bound SSE admission. The native
Gateway authentication boundary separately rejects duplicate bearer credentials,
invalid Host and Origin.

The opt-in real-Hand contract at `tests/support/native_hand_relay.rs` invokes
actual native Server and GitLab binaries, compares GitLab's direct and relayed
tool catalogs and structured results, runs Server terminal and job operations,
and verifies that an interactive Server job survives Gateway reconstruction.
The dedicated Gateway CI builds both Hand executables and runs this test with:

```sh
cargo test --locked --manifest-path services/gateway/Cargo.toml --lib native_hands::real_server_and_gitlab_hands_preserve_native_tools_across_gateway_restart -- --ignored --nocapture
```

This test is ignored in the ordinary owner suite because independently owned
Hand binaries are not implied by building Gateway alone; the dedicated CI
runs it explicitly after compiling both Hands. No production service, panel,
user credential or external network is required.

The Gateway's canonical deployment entrypoint is in `services/gateway/`.
Coolify watches only `services/gateway/**`. The shared Rust dependencies are
derived from Cargo manifests for validation; deploy Gateway explicitly when
an affected shared dependency changes.

## Launch modes and packaging

The generic Compose starts the local container mode (`--local`) with an
explicit loopback public origin in `SERVICE_URL_GATEWAY` and a host port
bound only to 127.0.0.1. This is the same required origin input in every
OIDC-enabled mode; there is no fallback.
The local launcher adds the existing local identity fixture host mapping.
The generated Coolify Compose uses `--public`, removes the host port and
lets Coolify manage the single `SERVICE_URL_GATEWAY_8000: /` route.
No Preview deployment or additional public alias is required.

- `GATEWAY_TEST_MODE=true`: loopback-only synthetic test listener.
- `--local`: local container mode with OIDC, service authentication,
  Valkey, and a loopback public origin.
- `--public`: requires HTTPS issuer and public origin, an explicit named
  deployment/discovery namespace, port 8000, canonical private Valkey
  endpoint and existing service authentication. Control Panel API/UI origins
  are optional: absent `CONTROL_PANEL_URL` / `CONTROL_PANEL_UI_URL` disables
  only the corresponding administration reverse proxy (HTTP 503 and no
  WebSocket relay for an absent API). Configured origins must be canonical
  private endpoints. Neither administration application is required for
  Gateway startup, MCP authorization, discovery, execution or audit. Both local and public modes require the existing public PKCE client ID and provisioning service-account token; Gateway provisions the node role before readiness. Introspection uses a separate API application registration with a valid application JWT key. Verify its registration and protected key reference before deployment. See [configuration](../../docs/oidc.md).

Gateway owns the browser callback, refresh and logout, with a bounded process-local session store. API delegates verification through the authenticated internal metadata and verification routes; the matching UI has no OIDC SDK. No new Preview deployment or additional public alias is required.

The deployed modes use a fixed non-root user, read-only filesystem and
dropped capabilities. SIGTERM/SIGINT stops admission and drains for at most
20 seconds inside the 35-second Compose stop grace, including the bounded telemetry shutdown. Completion of in-flight
effects after that deadline is not guaranteed. `/health` reports the
Coolify `SOURCE_COMMIT` when supplied (with `BUILD_SHA` for local tests).

## Gateway-owned MCP invocation audit

Gateway is the **single required owner** of authenticated public MCP invocation
history. It records admission and completion in its private append-only journal,
without using an MCP-to-MCP proxy or Control Panel write callback. During
Gateway-first deployment, older Hand images may briefly retain their previous
Panel event publisher; they are replaced in the second release, not preserved
as a fallback or feature of Gateway. Hands retain independent native
execution/job evidence and direct OpenTelemetry export through OTLP.

The Gateway always opens and locks its durable journal **before** accepting
traffic. The production path is fixed at
`/var/lib/briareus/gateway/audit/events.ndjson`, in the persistent named
`gateway-audit` volume; the runtime UID is `10001`. There are **no environment
flags or variables for switching MCP audit on or off**. The journal's
non-configurable 256 MiB budget is enforced before dispatch. If the mount,
writer lock, existing records or capacity are invalid, startup or MCP admission
fails closed. Production must provision and monitor this volume; operators
must arrange owner-authorized retention/archiving before exhaustion. Journal
files must never be truncated or deleted under a running Gateway.

Each admitted exchange synchronizes a `started` record before the first
upstream byte is sent. For parsed `tools/call` JSON-RPC requests, Gateway then
synchronizes a small `identified` record containing only the validated tool
name as soon as the Hand consumes the request body, before execution finishes.
The terminal `completed` record is synchronized at response EOF.
Early upstream connect, timeout or protocol rejection writes the actual
returned HTTP error code as a terminal record. A dropped response/transport
ticket appends a synchronized **interrupted** terminal record; a process crash
can prevent that write, so on restart an
unpaired historical admission is classified **interrupted**, never live
`processing` and never success. The private projection includes a
`phase` field for `processing`, `finished`, or `interrupted`.
A completed HTTP response whose exact JSON-RPC result cannot be observed is
`finished` with an **unknown MCP tool result**; it is not misrepresented
as successful tool execution. Request identity inspection remains bounded to
1 MiB. Response classification now reads the **standard JSON-RPC outcome
envelope incrementally**: `jsonrpc`, correlated `id`, final `resultType`,
`result.isError` or protocol `error`. The reader skips image Base64,
`content`, `structuredContent` and other provider payloads without buffering
them, including across JSON and SSE chunks. One 8-entry queue of at most
32-KiB chunks per request and 64 concurrent parsers bound Gateway memory and
execution; queue backpressure is interruptible by the admitting token's expiry.
A complete large Coolify list or inline Appium PNG is classified by its
envelope, **not by a 64-KiB payload threshold**. Corrupt/incomplete, encoded
or nonconforming envelopes remain explicit audit failures, never successes.
Original streaming response bytes and private provider data are unchanged.
Raw arguments, native output, credentials and MCP session IDs never enter the
journal. The original HTTP stream and backpressure remain unchanged.

Gateway emits sanitized OTLP tool-result measurements from the same boundary.
The normal `OTEL_ENDPOINT` setting controls only external telemetry export;
**it never disables the mandatory local MCP audit**. For native isolated tests
only, audit files are placed under that fixture's private `HOME` and port,
not the production data volume.

Readback uses Gateway's existing internal service-token and canonical Host
checks at `GET /internal/audit/v1/events` with a bounded byte cursor. Control
Panel API is solely an authenticated read client through
`GET /admin/api/calls/gateway`. The administrative applications are not needed
for MCP authorization, execution, storage or recovery. Historical Panel audit
rows are retained for data continuity. Old deployed Hands are replaced only
after Gateway journal acceptance; no legacy publisher remains in the final
source or deployed runtime.
Gateway's protected read-only projection is
`GET /internal/audit/v1/recent?limit=<1..100>&before=<start-byte-offset>`
(`before` optional). It paginates only verified `tools/call` admissions newest-first, excluding
initialization, `tools/list` and other protocol traffic; the raw audit still
retains every admission. Each page includes the exact cumulative number of
identified tool calls in `total_calls`, `has_more`,
`next_before`, journal occupied/capacity bytes and safely joined completion
outcomes. The admission counter is rebuilt from the fully validated journal
at startup and updated only after the synchronized append; an index of small
start/completion byte offsets enables bounded per-page disk reads without
rescanning all entries. Terminal interruptions and recovered orphaned
admissions remain distinguishable from ongoing work and fully observed
results. No subject, client ID,
request body, tool arguments or response content is ever returned. The fixed
256 MiB durable journal budget is still a hard fail-closed bound; the count is
not a claim of infinite physical retention or an excuse to delete history.
The original raw byte-cursor reader remains for authenticated export and
external archiving. Control Panel never mutates Gateway's journal.

### Optional read-only call inspection

The separate private `POST /internal/audit/v1/detail?id=<start-byte-offset>&node=<canonical-node>`
requires the internal service credential plus a Gateway-verifiable browser
ticket/OIDC token in the request body. An operator with the exact configured
node role may inspect that node's calls regardless of subject or client.
The selector must match the receiving Gateway's configured node, never a
caller-provided routing or authorization claim. Unknown IDs and mismatched
nodes return not found. Results are not cached by HTTP clients. The
recent-list still carries no account information. New identified calls can
report a stable node-local technical account alias generated from an
authenticated identity mapping kept in the existing protected journal. It
does not reveal a raw subject or client ID. For new calls, the private detail
and actor lookup may also return the verified OIDC `username` as `login` when
it differs from the subject. That login is never present in public recent
lists or realtime snapshots. The stable technical alias remains available. No label is inferred for historical
records or when a bounded 4,096-account mapping is exhausted. An explicitly
requested private `POST /internal/audit/v1/actors?node=<canonical-node>`
accepts `{token, ids}` (1–100 unique offsets) under the same authorization;
it returns per-ID technical actor aliases, optional verified OIDC logins, or
null without loading any call body.
Each authenticated MCP session receives a random display alias scoped to its
lifetime. The private call summary includes that alias when present. A
completed call can also include the trace and span IDs of the sampled
`gateway.mcp.tool` span. The journal and ClickHouse metadata retain these
identifiers and the account alias. The verified login stays in the private
journal. List responses and realtime snapshots omit all three identifiers and
the account alias. No transport session header is stored.

The shipped Compose configuration sets `GATEWAY_MCP_DETAIL_CAPTURE=history`.
An empty setting also selects history if ClickHouse is configured. This
captures all Hands at the Gateway. The wire limits are 1 MiB for a tools/call
request and 4 MiB for a JSON or SSE response. The writer preserves the
correlated JSON-RPC result or error, including tool-specific fields. HTTP
headers are never copied. The filter masks known credential fields and common
inline secrets. Arbitrary output may still contain sensitive data. Operators
with the node role can inspect other callers' records. Treat the volume,
backups and node access accordingly.

Only metadata can be replayed from the local journal. The bounded in-memory
window holds up to 128 calls, 48 MiB and five minutes since capture. A restart
or prolonged outage before insertion can lose unflushed bodies. Older calls
without recorded bodies still show their summary. The authenticated detail
route reads ClickHouse on a cache miss. The list and WebSocket never include
the payloads. Set `off` to disable body capture and retrieval. Existing JSON
selections keep the legacy restricted in-memory projection only.

## OIDC diagnostics

Gateway telemetry starts before OIDC verifier/client discovery and role provisioning. Startup failures are emitted with fixed component/failure categories. Browser login callback failures are recorded as warnings for caller rejections or errors for provider/verification failures. Diagnostics never include credentials, tokens, claims or raw provider responses.
