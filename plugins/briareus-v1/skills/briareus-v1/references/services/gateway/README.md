# Briareus V1 Gateway

The sole deployable public Gateway for V1 is native Rust.
Gateway-owned identity and native transport are deployed on both production nodes. Use the matching Control Panel UI/API; the retired transport-only and browser-owned identity contracts are not supported deployment targets. See [coordinated identity migration](../../docs/oidc.md#coordinated-production-migration).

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
- `infrastructure/`: OIDC SDK and provider provisioning, discovery, MCP backend
  connections and private runtime-policy client.
- `presentation/`: typed HTTP/identity DTOs, cookie and WebSocket admission,
  HTTP status/redirect mapping, reverse proxy, MCP SDK facade and transport
  session manager. Browser session transitions are delegated to application;
  the HTTP adapter does not own the provider SDK or session store.

The built-in catalog is consumed directly from the shared service catalog owner,
not duplicated inside Gateway. Inner layers do not import concrete HTTP/provider adapters. The Gateway and
Control Panel use explicit typed configuration, domain models, ports and wire
contracts. Arbitrary external MCP tool schemas and result payloads remain SDK
values at the provider boundary; they do not justify weakening core contracts.
The retired Python Gateway is retained solely as an active isolated contract
fixture, not as deployable code.

## Implemented and locally tested

- HTTP reverse proxies for `/admin/*` (UI) and `/api/*` (Control Panel API),
  preserving body, query, auth headers, cookies, streaming, redirects and
  forwarded headers. Separate `Set-Cookie` fields are preserved rather than
  reproducing Python's merged output.
- Exact external OIDC resource metadata for registered/discovered MCP paths;
  JWT verification for all seven configured Python algorithms via shared Rust
  OIDC, signature, issuer, audience,
  expiry, client identity and node role, including both list and organization
  grants. Optional RFC 7662 opaque-token introspection uses a 5-minute issuer
  metadata cache and bounded SHA-256-keyed 30-second principal cache.
- Dynamic node-scoped Valkey discovery, private readiness probe with strict
  service/environment match, 5-second snapshot, no stale availability on
  discovery failure. The readiness response is capped at 4096 bytes while
  streaming, including responses without Content-Length. No database or
  local identity issuer inside Gateway.
- Official `rmcp` per-provider Streamable HTTP facade with separate frontend
  sessions and **two reusable backend MCP connections per Hand**, including
  `initialize`, tools, typed JSON schemas, resources and prompts. All MCP
  requests authenticate the caller before looking up session state. Each
  session belongs to the verified subject and OAuth client, independently
  of bearer rotation. The limit is 128 concurrent frontend sessions per
  Hand; explicit deletion releases capacity. Response delivery and standalone
  SSE are bounded by the admitting token's expiry. Duplicate credentials or
  session headers are rejected. The public Bearer never reaches a private
  Hand. A changed backend identity/URL creates a fresh frontend and backend
  pool. Only an interrupted backend initialize response permits one bounded
  retry within the existing connection timeout. Automatic SDK POST replay
  after an HTTP 404 is disabled: a transport failure invalidates that backend
  generation, and a later independent request reconnects. A request that may
  already have executed returns an error, never an automatic business retry.
  Replacing a failed generation may interrupt its other in-flight requests;
  those are not replayed either. The existing private Control Panel MCP timeout
  policy is read with the unchanged service credential and a five-second
  local cache; zero remains unlimited, and metadata calls retain at least
  thirty seconds. API policy lookup failure denies the call before dispatch; only an explicit zero policy permits unlimited calls.
- Browser realtime, operator and CDP WebSocket relays with exact Origin,
  `briareus.v1` plus a session-bound nonce or external bearer subprotocol,
  private Control Panel forwarding, text/binary messages, bounded payload
  size and expiry/revocation-triggered close. Connect and frame writes are
  interruptible by authority expiry/revocation; connect is limited to 10 seconds,
  a write to 5 seconds and a close attempt to 250 ms. Authority is rechecked
  on write wakeups and at 100 ms intervals. If a blocked write is canceled,
  both transports are dropped without retrying or flushing a partial frame;
  a graceful close code is best-effort in that case.

The tests call isolated local Python FastMCP providers and an RSA/JWKS/OIDC
fixture; the retired Python Gateway under `tests/fixtures/gateway_reference` is used as the reference
for schema and result parity. No real account tokens or production services
are accessed. Rust tests and Clippy run without Docker.

## Observability

Gateway uses the shared native OTLP/HTTP exporters with the existing
`OTEL_ENDPOINT`, `OTEL_BEARER_TOKEN`, `OTEL_NAMESPACE` and optional
`OTEL_METRIC_EXPORT_INTERVAL_MS`. Its service name is `briareus-gateway`.
HTTP admission counters, error/rejection counts, response-header duration and
sanitized spans are recorded by bounded route category and HTTP status; these
are not MCP tool completion or WebSocket lifetime metrics. For server errors,
logs and spans also carry a bounded `gateway.failure` category: `proxy_connect`,
`proxy_timeout`, `proxy_transport`, `proxy_response_build`, `upstream_http`,
or `unclassified`. This distinguishes an upstream HTTP 502 from a locally
generated 502 without logging request paths, credentials, or raw provider errors.
Health probes are excluded. Exporters are disabled when no endpoint is configured.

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
.venv/bin/ruff check services/gateway/tests
.venv/bin/python services/gateway/tests/check_http_parity.py -q
.venv/bin/python services/gateway/tests/check_oidc_parity.py -q
.venv/bin/python services/gateway/tests/check_introspection_parity.py -q
.venv/bin/python services/gateway/tests/check_discovery_parity.py -q
.venv/bin/python services/gateway/tests/check_mcp_parity.py -q
.venv/bin/python services/gateway/tests/check_python_mcp_parity.py -q
.venv/bin/python services/gateway/tests/check_websocket_parity.py -q
.venv/bin/python services/gateway/tests/check_catalog_parity.py -q
.venv/bin/python services/gateway/tests/check_runtime_packaging.py -q
.venv/bin/python services/gateway/tests/check_concurrent_mcp_sessions.py -q
.venv/bin/python services/gateway/tests/check_telemetry.py -q
```

The Gateway's canonical deployment entrypoint is in `services/gateway/`.
Coolify watches only `services/gateway/**`. The shared Rust dependencies are
derived from Cargo manifests for validation; deploy Gateway explicitly when
an affected shared dependency changes.

The retired Python code is an isolated protocol-test reference; it has no
deployment, image recipe, lock, Compose entrypoint or production watch.

## Launch modes and packaging

The generic Compose starts the local container mode (`--local`) with an
explicit loopback public origin and a host port bound only to 127.0.0.1.
The local launcher adds the existing local identity fixture host mapping.
The generated Coolify Compose uses `--public`, removes the host port and
lets Coolify manage the single `SERVICE_URL_GATEWAY_8000: /` route.
No Preview deployment or additional public alias is required.

- `GATEWAY_TEST_MODE=true`: loopback-only synthetic test listener.
- `--local`: local container mode with OIDC, service authentication,
  Valkey, and a loopback public origin.
- `--public`: requires HTTPS issuer and public origin, an explicit named
  deployment/discovery namespace, port 8000, canonical private API/UI/Valkey
  endpoints and existing service authentication. Both local and public modes require the existing public PKCE client ID and provisioning service-account token; Gateway provisions the node role before readiness. Introspection uses the separate existing confidential resource client. No provider registration changes are required. See [configuration](../../docs/oidc.md).

Gateway owns the browser callback, refresh and logout, with a bounded process-local session store. API delegates verification through the authenticated internal metadata and verification routes; the matching UI has no OIDC SDK. No new Preview deployment or additional public alias is required. The old Python verifier is a test reference only, outside the API image and Watch Paths.

The deployed modes use a fixed non-root user, read-only filesystem and
dropped capabilities. SIGTERM/SIGINT stops admission and drains for at most
20 seconds inside the 35-second Compose stop grace, including the bounded telemetry shutdown. Completion of in-flight
effects after that deadline is not guaranteed. `/health` reports the
Coolify `SOURCE_COMMIT` when supplied (with `BUILD_SHA` for local tests).
