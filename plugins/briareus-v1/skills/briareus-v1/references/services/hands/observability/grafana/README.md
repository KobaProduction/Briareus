# Grafana Hand (Rust) — upstream port in progress

Independent native MCP backend for Grafana, exposed by the Gateway at
`/observability/grafana/mcp`. Register a Grafana service account token and
base URL in Control Panel. Each tool resolves an explicit `account_id` using
the shared account directory; no provider credentials are exposed to agents.

The first development stage ports the official Go MCP
[grafana/mcp-grafana v2.5.0](https://github.com/grafana/mcp-grafana/tree/v2.5.0)
to Rust. See [upstream port inventory](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/observability/grafana/UPSTREAM.md) and
[tool coverage manifest](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/observability/grafana/upstream-tools.json) for exact scope and gaps.

## Current development surface

- Search dashboards and folders; fetch current and saved classic dashboard
  JSON, summaries, properties, panel queries, and version history. Native v2
  reads, summaries, panel queries and property access preserve the stored schema.
- Create/update classic dashboards by full model or deterministic JSONPath
  patches; create native v2 objects, patch or replace with resourceVersion;
  create folders with optional UID and parent UID. Full v2 replacement requires
  explicit overwrite, confirmation and expectedResourceVersion. Library panel
  query resolution and variable interpolation remain pending.
- Filter and page datasources, inspect safe metadata, check datasource health,
  create/update non-secret settings after reviewing one of 63 upstream schemas.
- Execute bounded PromQL and LogQL; discover Prometheus metric metadata/names,
  labels, and Loki labels; inspect Loki index stats and patterns.
- Search Tempo traces, fetch trace frames, discover attributes and query
  TraceQL metrics using native Tempo endpoints.
- Query Graphite metrics, discover metric tree and tags, calculate returned
  sample density and gaps (which may reflect datasource consolidation).
- Read and manage Grafana-managed rules, group evaluation intervals, contact
  points, notification policy trees, mute timings and silences; inspect
  organization users, teams, roles and
  resource permissions; generate dashboard/Explore links and inspect installed
  plugins. Read annotations and tags; create/patch/delete
  annotations, list/get/create/delete local snapshots.
- Query CloudWatch metrics and Logs Insights, Google Cloud Logging, Azure
  Monitor, X-Ray, Quickwit, Pyroscope and Database Observability using bounded
  provider routes; audit Loki label strategy and sample/diff Tempo traces.
- Manage notebooks and incidents with confirmed writes and inspect provisioning
  repositories; render stored dashboard/panel PNGs and notebook PDFs.
- Read Agent Observability resources, inspect/install Grafana plugins, fetch
  official documentation excerpts, read query examples and generate Alloy
  label configuration.
- Inspect PostgreSQL, MySQL and MSSQL metadata and execute a restricted
  SELECT projection; read limited InfluxQL and configured-index Lucene queries.
- Read and update OnCall alert groups, inspect schedules, shifts, users and
  teams through the public API when the endpoint shares the Grafana origin.
- Submit explicitly confirmed Assistant prompts over bounded SSE; access
  allowlisted API metadata; display Prometheus and Loki frames through a
  capability-checked MCP App resource.
- List configured Briareus accounts and their safe connection metadata.

The 145 registered tools cover all 142 upstream tool names; many implement
restricted subsets. No arbitrary HTTP method/path or arbitrary SQL is exposed. Datasource credentials
are not accepted; configure them in Grafana UI. Tool-name coverage is complete; full behavior parity and release acceptance remain incomplete.

## Runtime policy and safety

The Grafana Hand has no provider-specific environment variables or shared
variable settings. Existing Briareus private service credentials, discovery
and telemetry configuration remain inherited infrastructure inputs.
The persisted runtime policy belongs to Control Panel (Grafana → Parameters).
The Hand has no separate database. Core groups (connection, metrics, search,
dashboards, datasources, stored panel queries, navigation and alerting) are
enabled by default in read-only mode. All other categories are opt-in. Write
operations require the administrator's write switch, provider RBAC and explicit
confirmation. All tool definitions remain listed regardless of policy. The durable authority
is read on every tools/call with no cached grant; disabled calls return an
explicit Control Panel error. Policy unavailability fails closed.
Changes govern new invocations, not already admitted in-flight operations.

Stored panel queries and the MCP App require their relevant source categories;
Prometheus does not require Loki. API Request is allowlisted and cannot bypass
the disabled folder/datasource categories. Optional integrations do not require
external provider services at startup. Release acceptance remains separate.

Updates verify dashboard identity and version and never force overwrite.
Rule-group interval and notification-tree changes compare the current provider
object against a caller-supplied snapshot before writing. These Grafana
provisioning endpoints do not supply a documented atomic CAS token; preflight
comparison is not protection against all concurrent provider-side changes.
Datasource discovery projects safe metadata; provider error bodies are
omitted. Local snapshots expire within a bounded interval and external
snapshot creation is not exposed. Query windows, result sizes and point
counts are bounded; upstream cost and cardinality guardrails are not fully
ported. Bounds do not establish the cost of a provider query.

## Local validation

Run from the owner directory:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
```

Run `tests/check_mcp_contracts.py` with the repository's frozen Python
test environment after building the native binary. The synthetic fixtures
exercise the registered tool surface; they do not prove live Grafana or
complete upstream behavioral parity. Compose publishes no port; the Gateway
owns external OAuth. The official MCP Go server is not a runtime dependency.
