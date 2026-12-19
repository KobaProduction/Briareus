# Briareus V1 / SigNoz

The native SigNoz Hand provides 19 tools for telemetry and account-scoped alert management on
`/observability/signoz/mcp` through Gateway. Its canonical private service is
`signoz-mcp-hand`. In deployed V1, credentials and alert grants
are read from the `signoz_hand` schema in the node's shared PostgreSQL
database rather than Panel API. The SigNoz Hand owns its account records and
alert grants; the Panel administers them through its private API. Tambov deployment and real read-only MCP calls have been accepted; the
full 14-Hand cold-start-without-Panel/extended-outage matrix remains open.

## Runtime contract

- `shared/hand-required/hand-core` owns account resolution, bounded HTTP/TLS transport,
  credential-safe errors and direct OTLP telemetry. Gateway owns public MCP audit.
- The MCP interface exposes two object tools and 17 JSON-value tools.
  JSON-value tools retain the wrapped `structuredContent.result` and raw JSON
  text fallback. Provider envelopes are not silently flattened.
- The process-local provider HTTP pool is bounded by
  `RUST_PROVIDER_HTTP_CACHE_ENTRIES` (default 32, range 0–256). Changes to account
  revision, credentials, URL or TLS settings invalidate pooled clients.
  Account grants are revalidated on every call.
- Public MCP invocation audit is persisted in Gateway independently of Panel.
  This Hand retains direct OTLP metrics/spans/logs and owner-controlled alert
  policies. `/health/observability` reports `audit_owner: gateway` and
  whether direct OTLP is configured.
- OTLP/HTTP exports use `OTEL_ENDPOINT`, optional runtime-only
  `OTEL_BEARER_TOKEN`, `OTEL_NAMESPACE` (default briareus),
  `OTEL_SERVICE_NAME` (briareus-signoz) and
  `OTEL_METRIC_EXPORT_INTERVAL_MS` (default 30000).
  Empty endpoint disables exporters. Collector redirects are rejected.
  Verify real collector delivery independently.
- The shared discovery runtime uses authenticated Valkey and node-scoped
  service leases. `RUST_MCP_DISCOVERY_ENABLED=true` requires protected
  `VALKEY_PASSWORD` and `DEPLOYMENT_ENVIRONMENT`. Readiness must not be claimed
  before registration. The private health route is `/health/discovery`.

## Alert management

The alert tools use the SigNoz v0.143 rule API (v2 rules and timeline, v1 active
alerts and v2 notification channels). Rule-list reads can fall back to v3 when
v2 is unavailable. Read rules, active alerts, history, safe channel metadata
and query preview without granting write permission. Preview evaluates a
query over a selected time range; it does not dispatch notifications.

Control Panel → Connections → SigNoz → account editor → Permissions grants
rule changes and, separately, test notification delivery per account. Both are denied by default. Every
mutation requires explicit confirmation and a fresh authenticated policy
read bound to the immutable account ID and current account revision.
An account edit revokes its old grant. Create disabled rules first, then
explicitly enable them. Existing-rule mutations require the observed update
revision; the upstream API has no atomic compare-and-swap, so concurrent
external edits still require coordination. No mutation is automatically retried.

A delivery test sends an actual notification, not a dry run. It requires a
selected channel, separate permission and a unique request ID. The test
supports v2alpha1 basic threshold rules, uses a distinct test rule name and
routes all thresholds to the selected channel without policy routing.
Process-local deduplication retains recent request IDs for ten minutes;
it is not durable across restarts. A provider acknowledgement is not proof
of delivery. Do not retry an uncertain delivery, and do not test against
production notification channels without explicit authorization. Channel
configuration and credentials are excluded from results; never put secrets
in rule text, labels or query expressions.

## Deployment

Deploy only the service-owned `docker-compose.coolify.yaml` on branch `v1`
with base directory `/services/hands/observability/signoz`, private network
and Watch Paths `services/hands/observability/signoz/**`. The generic Compose
uses the existing node-scoped external network. No public host port is
published. The process runs non-root with read-only filesystem, dropped
capabilities, and `SIGNOZ_MEMORY_LIMIT` (default 256 MiB). Healthcheck checks
the private listener; verify discovery and a real authenticated MCP call too.

The canonical deployment injects runtime-only `BRIAREUS_SERVICE_TOKEN` and
`VALKEY_PASSWORD` from existing node Shared Variables. No separate OAuth configuration is required. The deployed SigNoz binary does not consume any Panel URL for account
resolution or alert policy, and current generated Compose omits that variable. It defaults to a
loopback listener (`127.0.0.1:18081`); only isolated private containers may
bind all interfaces on port 8000. Scope private MCP Hosts and Origins to
the service alias and loopback. Keep exactly one active service alias.

Verify the saved Coolify source, private network, configuration references,
revision, readiness, accounts and authenticated calls after deployment.
Preserve existing data and do not start a competing retired resource.

## Local validation

From the repository root, without Docker or production credentials:

```sh
cargo fmt --check --manifest-path services/hands/observability/signoz/Cargo.toml
cargo test --locked --manifest-path services/hands/observability/signoz/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/observability/signoz/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/observability/signoz/Cargo.toml
```

The `cargo test` command also runs four native executable integration suites:
`native_discovery.rs` (real RESP authentication, lease renewal and withdrawal),
`native_network_safety.rs` (Host/Origin, credential boundaries, redirects,
provider error redaction, account rotation and bounded responses),
`native_otel_safety.rs` (all three OTLP signals and redirect-safe bearer handling),
and `native_mcp_contracts.rs` (19 MCP tools, provider wire parity, audit, alert permissions,
notification deduplication, mutation acknowledgements and typed OTLP errors).
All endpoints in these tests are synthetic and use real Rust MCP processes.
SigNoz owner tests and its dedicated GitHub Actions workflow no longer require
Python or uv. Passing local contracts does not certify live deployment or
collector acceptance.
