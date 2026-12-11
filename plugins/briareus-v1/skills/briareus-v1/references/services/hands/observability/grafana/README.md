# Grafana Hand (Rust) — upstream port in progress

Independent native MCP backend for Grafana, exposed by the Gateway at
`/observability/grafana/mcp`. Register a Grafana service account token and
base URL through the administrator UI. The deployed Hand resolves `account_id` from its encrypted
`grafana_hand.owner_accounts` table and enforces its independent
owner-local tool policy. The Tambov migration and two activated accounts were
verified through the private owner contract on 2026-12-09. It does not
resolve provider credentials through Control Panel API.
No provider credentials are exposed to agents.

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

Grafana Hand owns its tool policy in the `grafana_hand` schema of the existing
node PostgreSQL database. Control Panel (Connections → Grafana → account editor → Permissions) is a
management client of the fixed private, service-token-authenticated policy
endpoint. Policy scope is node-wide, not per-account.
Core groups (connection, metrics, search, dashboards, datasources, stored
panel queries, navigation and alerting) are enabled by default in read-only
mode. Optional categories and writes are opt-in. The administrator chooses
**Deny execution**, **Ask in chat** or **Allow automatically** for writes;
permissions always remain scoped to enabled modules and individual exclusions.
Write operations still require provider RBAC and their own explicit confirmation.

The [shared Grafana policy contract](https://github.com/KobaProduction/Briareus/blob/v1/shared/contracts/grafana/README.md)
owns the classified catalog and common admission predicate. `tools/list`
publishes **all read/write tools in enabled modules**, independently of
write permissions and individual tool-execution exclusions. Disabled modules
remove every one of their tools from discovery. The current default modules
publish 31 tools (24 allowed reads and seven denied writes), not the complete
145-tool inventory. `tools/call` checks current policy and rejects disabled
modules, forbidden individual tools and unapproved writes before contacting
Grafana. In Ask mode an eligible write requires an interactive consent response: declared
MCP form Elicitation is used when supported, otherwise clients advertising
MCP Apps receive an embedded confirmation card with explicit **Allow once**
and **Cancel** controls. The card returns a single-use widget-only nonce
(5-minute expiration) to a UI-only completion tool, which rechecks the exact
stored request, latest policy revision, module and write permission before
execution. Cancelling, expiration, changed policy, and replay cannot execute
the operation. Generic clients without either capability receive a normal
tool-level denial, not an unsupported `input_required` envelope. ChatGPT's
native MCP write-tool approval controls are an independent platform-level
permission, **not** a signed attestation that can replace the Hand's Ask
policy. No provider request is made for denied calls, and an unavailable owner
policy still fails closed at discovery and invocation. Administrators can exclude individual tools within an
enabled category. Group switch, exclusions, writes and dependencies intersect.
The Hand checks its classified inventory against actual tool metadata at
startup. Policy reads fail closed on owner-storage failure, not on absence of
Control Panel. Account resolution uses Grafana Hand-owned encrypted account state, independently
of the Control Panel. Owner-local provider credentials and policy remain
authoritative without the administration UI/API. Public MCP invocation audit has moved
to Gateway; Grafana continues direct OTLP export and owner-managed policy.

The connection editor shows compact rows for enabled modules; disabled modules
are available only under expandable **Add modules**, and per-tool overrides
appear within an expanded enabled module. Each edit is revision-checked and
automatically saved; stale revisions require reload. The owner inventory
remains 145 tools. The default 8 modules publish 31 tools (24 allowed reads,
seven visible but denied writes) for ordinary clients. When Ask is active,
MCP Apps-capable clients additionally receive one **app-only** completion tool
that must remain hidden from the model. Individual execution denials do not
hide tools in enabled modules. Changes to tool visibility require the MCP
client's catalog refresh; changes to invocation permission are effective
immediately. A policy edit never restarts the provider or mutates Grafana data.

**Grafana-only, opt-in agent-level ChatGPT inline approvals:** the
[Grafana inline write decision workflow](../../../../docs/hands/inline-chat-approvals.md)
lets the agent describe a scoped **write** action, present a short inline
confirmation and resume after a new user message. When explicitly enabled
in the administrator, eligible Ask-mode writes return a structured
`approval_required` proposal with a bounded 15/30/60-minute work window
(default one hour), selected account/tool and current policy revision.
Reads never require this approval. Admin **Reset requests** increments the
revision, invalidating outstanding one-use MCP challenges. A chat message
alone does not issue a trusted server grant. This is not the MCP Apps card described
below and does not create an owner-authorized session. The Hand still denies
writes until its own policy and provider checks admit them; never turn global
writes on for all callers as a workaround.

The in-chat consent card is a client-mediated user interaction, not a
cryptographically authenticated human-gesture attestation or reusable grant.
Its unguessable nonce is intentionally delivered in tool-result `_meta` only,
hidden from the model under the MCP Apps contract. The Hand accepts no caller
arguments to override the stored operation. This flow remains scoped to one
action with expiry/replay safeguards and does **not** authorize writes across
the conversation. Actual ChatGPT widget rendering and action delivery must
be accepted separately from native synthetic MCP tests.

### Existing policy cutover

Reuse the existing node database and `POSTGRES_DATABASE`,
`POSTGRES_USERNAME`, `POSTGRES_PASSWORD` (the same protected runtime-only
environment shared-variable reference used by Skills Manager). Verify the
saved references, target node, original policy and recoverable PostgreSQL
backup before publication. No new database service or password is required.

On startup, a transaction-scoped advisory lock serializes initial ownership
transfer. If the owner schema is absent, a complete existing
`public.grafana_runtime_settings` row is locked, validated and copied to the
new schema. The original category serialization, write permission and
revision are retained in the owner row's immutable recovery snapshot.
The old row is neutralized to no categories/no writes and guarded against
legacy writes in the same transaction. The new policy preserves its original
revision and permissions. This prevents an old Hand from admitting actions
using stale legacy grants. The old panel's legacy schema remains structurally
unchanged. No old reader can re-enable the legacy policy. A genuinely fresh
database initializes the core read-only profile; an incomplete legacy
schema or invalid existing owner state fails closed.

After this transaction subsequent owner starts read only the owner schema.
The new panel proxies policy management; it does not open the owner tables.
An independently deployed older panel/Hand may temporarily report unavailable
or deny Grafana calls during cutover. Do not fall back to legacy writes.
An image rollback alone does not reverse the authority transfer. A reviewed
reverse transfer of the latest owner policy, with both writers quiesced,
is necessary before reopening the old writer. Preserve the recovery snapshot
and database backup. Local fixtures explicitly select
`GRAFANA_DATABASE_BACKEND=sqlite` and `GRAFANA_SQLITE_PATH`; production
uses PostgreSQL without fallback.

Stored panel queries and the MCP App require their relevant source categories;
Prometheus does not require Loki. Both stored-panel and App calls require the corresponding direct-query tool to be enabled as well. API Request is allowlisted and cannot bypass the disabled folder/datasource categories or their relevant tool exclusions. The App resource is exposed only when its rendering tool is admitted. Optional integrations do not require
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

The native `tests/native_wire.rs` suite launches the real Grafana Rust
binary with isolated SQLite policy stores, an in-process synthetic provider,
private account lookup and optional OTLP collector. Its 10 integrated tests
replace the 18 former Python contract groups: all 145 MCP tools, provider
read/write routes, dashboard v2, revision/preflight checks, safe datasource
schemas, alerting, OnCall origin restrictions, SQL, notebook/incident writes,
MCP App, Assistant and correlated telemetry. It exercises both all-enabled
and core read-only policies, without production credentials or Docker.

The dedicated Grafana CI now runs native Rust tests and PostgreSQL owner-policy
migration acceptance without Python or uv. Synthetic fixtures do not prove
live Grafana or full upstream behavioral parity. Compose publishes no port;
Gateway owns external OAuth. The official MCP Go server is not a runtime
dependency.
