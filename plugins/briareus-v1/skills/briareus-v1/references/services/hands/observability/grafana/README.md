# Grafana Hand (Rust) — upstream port in progress

Independent native MCP backend for Grafana, exposed by the Gateway at
`/observability/grafana/mcp`. Register a Grafana service account token and
base URL through the administrator UI. The deployed Hand resolves `account_id` from its encrypted
`grafana_hand.owner_accounts` table in the node's shared PostgreSQL database
and enforces its Hand-owned tool policy. The Panel administers accounts and
policy through the private owner contract. It does not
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

The 149 registered tools cover all 142 upstream tool names; many implement
restricted subsets. No arbitrary HTTP method/path or arbitrary SQL is exposed. Datasource credentials
are not accepted; configure them in Grafana UI. Tool-name coverage is complete; full behavior parity and release acceptance remain incomplete.

## Grafana 13 alert notifications (Briareus #618)

The Hand exposes four native MCP tools in the existing **Alerting** module:

- `grafana_notification_templates`: list/get named template groups from the
  selected Grafana account and namespace (`default`, `org-N`, `stacks-N`).
- `grafana_notification_template_preview`: validate/render an **unsaved**
  Grafana Go template against 1–16 bounded synthetic `firing`/`resolved` alerts,
  including groups. It uses Grafana's own templates-test endpoint; no active
  alert rule, notification routing or saved configuration is modified.
- `grafana_notification_templates_write`: create, update and delete named
  template groups, with an explicit caller confirmation. Updates require a
  current `metadata.resourceVersion`, checked by the provider atomically on PUT;
  deletion has a freshness preflight, not a provider-side atomic CAS.
- `grafana_test_contact_point`: send a **marked synthetic test** to one existing
  receiver and one chosen saved integration UID. Choose the receiver UID using
  the expanded `grafana_alerting_manage_routing` read operations `list_receivers`
  and `get_receiver` (these only expose safe metadata). The test POST references
  the saved integration without returning or transmitting its secret settings.
  The Hand returns provider acceptance, **not confirmation of Telegram delivery**.
  A supplied UUID request ID is fenced against accidental repetition within the
  running Hand, and an ambiguous send result is never retried automatically;
  no cross-restart exactly-once guarantee is claimed.

The core Alerting module publishes the four tools, but **write execution
is denied by default**. The Hand rechecks its authoritative revisioned
Deny/Ask/Allow policy, disabled-tool overrides and any interactive approval on
invocation, and requires a separate `confirm: true` for writes. Grafana's
provider RBAC still controls template read/write/delete, template preview,
and `alert.notifications.receivers.test:create`. Sender identity, existing
receiver and integration selection and an unambiguous synthetic payload are
required. No arbitrary HTTP, bot token, webhook credentials, source alert rule
mutation or separate Alerts Hand is introduced.

The Grafana 13 notification resources use
`/apis/notifications.alerting.grafana.app/v1beta1/namespaces/{namespace}/...`;
preview uses the distinct `/api/alertmanager/grafana/config/api/v1/templates/test`.
Version 13.0.2 is the requested target. The in-memory/provider fixture and
Rust wire contracts do not prove the configured service account's actual RBAC,
the installed Grafana release's preview behavior or physical message receipt.
No live test notification is sent during automated validation.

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
publish 35 tools (26 allowed reads and nine denied writes), not the complete
149-tool inventory. `tools/call` checks current policy and rejects disabled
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
of the Control Panel. Grafana Hand-owned provider credentials and policy
remain authoritative without the administration UI/API. Public MCP invocation audit has moved
to Gateway; Grafana continues direct OTLP export and owner-managed policy.

The connection editor shows compact rows for enabled modules; disabled modules
are available only under expandable **Add modules**, and per-tool overrides
appear within an expanded enabled module. Each edit is revision-checked and
automatically saved; stale revisions require reload. The owner inventory
remains 149 tools. The default 8 modules publish 35 tools (26 allowed reads,
nine visible but denied writes) for ordinary clients. When Ask is active,
MCP Apps-capable clients additionally receive one **app-only** completion tool
that must remain hidden from the model. Individual execution denials do not
hide tools in enabled modules. Changes to tool visibility require the MCP
client's catalog refresh; changes to invocation permission are effective
immediately. A policy edit never restarts the provider or mutates Grafana data.

**Grafana-only, opt-in agent-level inline approvals:** the
[agent chat workflow](../../../../docs/hands/inline-chat-approvals.md)
uses a 15/30/60-minute **agent work window** (default one hour) scoped to the
current chat, account, operation and resource. It is not a Grafana Hand
permission or server-side lease. Reads never prompt. For Ask-mode writes:

- **MCP Apps clients** keep the existing one-operation approval card
  (`grafana_finish_approval`), even when Inline is enabled.
- **Other clients in Inline mode** receive a structured unexecuted
  `approval_mode:inline` proposal for an agent-side chat button and new
  user-role turn. This does not bypass the Hand's current Deny/Ask/Allow gate.
- **Without Inline**, MCP form Elicitation or the MCP Apps card applies
  according to advertised client capabilities.

The reusable permission decision kernel now lives in
[`shared/tool-permissions`](https://github.com/KobaProduction/Briareus/blob/v1/shared/tool-permissions/README.md).
Grafana retains its own catalog, persistence and consent; other Hands may
adopt the shared kernel without inheriting Grafana prompts.

The MCP Apps card keeps the original operation and its one-use confirmation
separate from the agent's chat window. Cancellation, expiry and replay do not
execute a provider write; only the original approved operation is executed.
Real ChatGPT host behavior and native MCP wire tests remain distinct checks.

### Current policy schema and migration

The current wire contract has **one required default permission**:
`default_write_permission: deny | ask | allow`. The update must include all
current fields: `enabled_categories`, `default_write_permission`,
`write_permissions`, `disabled_tools`, `inline_approval_enabled`,
`inline_approval_minutes` and `revision`. Old boolean write flags and
partial request bodies are rejected; there is no second API mode or compatibility
fallback. The chat window is not a provider grant.

Grafana Hand alone owns schema `grafana_hand` and its revisioned policy.
Existing persisted owner schema v1 is converted **once**, transactionally,
to schema v2 at startup, preserving category selection, exact per-tool
exceptions, enabled tool exclusions, inline preferences and the policy
revision. The obsolete backup column is dropped, and the original public
policy importer and old-writer fence are retired. Current runtime reads and
writes only the v2 schema and rejects old JSON. A fresh database creates v2
directly with the read-only default. The Control Panel is a typed client; it
does not open the owner tables. Older API/Hand versions are not supported
against v2: use a consistent current release, never downgrade the database
marker. PostgreSQL is the production backend; a separate SQLite backend
requires an explicitly configured local/test path.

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
private account lookup and optional OTLP collector. Its 27 integrated tests
replace the retired Python contract groups: all 149 MCP tools, provider
read/write routes, dashboard v2, revision/preflight checks, safe datasource
schemas, alerting, OnCall origin restrictions, SQL, notebook/incident writes,
MCP App, Assistant and correlated telemetry. It exercises both all-enabled
and core read-only policies, without production credentials or Docker.

The dedicated Grafana CI now runs native Rust tests and PostgreSQL owner-policy
migration acceptance without Python or uv. Synthetic fixtures do not prove
live Grafana or full upstream behavioral parity. Compose publishes no port;
Gateway owns external OAuth. The official MCP Go server is not a runtime
dependency.
