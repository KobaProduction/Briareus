# Upstream compatibility inventory

Reference: [grafana/mcp-grafana v2.5.0](https://github.com/grafana/mcp-grafana/tree/v2.5.0),
released 2026-12-02, commit
`102adbb29e4bd8d57323d8df6f33aaa7d91b01bf`. Original license:
[Apache-2.0](LICENSE.upstream). The Rust sources are modified adaptations of
upstream contracts and algorithms; neither the Go runtime nor its binaries
are bundled.

The [machine-readable inventory](upstream-tools.json) records the 142
documented tools in the pinned README Tools table. all 142 have a Rust adaptation. The current MCP surface has 149 registered tools including
7 Briareus-specific tools. The status `adapted` means a native implementation
exists, not exact upstream behavioral parity. MCP names retain the Briareus `grafana_` prefix and calls use
the explicitly selected `account_id`.

| Upstream area | Rust owner | Remaining compatibility work |
| --- | --- | --- |
| Search, dashboards, versions, folders | grafana.rs, dashboard.rs, dashboard_native.rs, upstream.rs | Library panel resolution, nested folder path expansion, full JSONPath, variable interpolation |
| Datasources | datasources.rs, datasource_config.rs | 63 schemas and two-phase writes; complex fields, raw jsonData replacement, legacy fallback, parallel health checks pending |
| Prometheus | queries.rs, upstream.rs, special.rs | Native frames, histogram query; exact normalized results, cost and cardinality guards, metric filters, compatible datasource flavors pending |
| Loki | queries.rs, upstream.rs, loki_analysis.rs | Bounded label audit, queries, stats and patterns; full output and label/performance guardrail parity, VictoriaLogs pending |
| Tempo | upstream.rs, special.rs, tempo_extra.rs | TraceQL docs, traces, metrics, diff and sampled exception grouping; exact grouping placeholders, links, version selection and trace visualization pending |
| Annotations, snapshots | upstream.rs | Graphite annotations, external snapshots and secret-safe delete-key lifecycle |
| Alert notification templates/test | notifications.rs, alerting.rs | Grafana 13 beta TemplateGroup, synthetic preview and saved receiver integration test; exact Grafana 13.0.2 provider RBAC and notification receipt require independent acceptance |
| Alerting | alerting.rs | Grafana-managed rule/group interval, contact point, policy-tree and mute-timing writes supported. Runtime-state merge, normalized paging/filtering, external Alertmanager routing and datasource-managed writes, full query validation remain pending |
| Admin and navigation | admin.rs, navigation.rs | Per-call organization switching, public URL detection, shortening, legacy Explore and provisioning previews |
| Graphite | graphite.rs | Full time grammar, hinting and stored-resolution density parity |
| CloudWatch, Cloud Logging, Azure Monitor, X-Ray, Quickwit | cloud.rs, cloud_extra.rs, cloudwatch_logs.rs | Bounded native queries/discovery and Logs Insights polling; exact result models, backend-specific query modes and live cancellation behavior |
| Pyroscope | profiling.rs | Connect discovery and native profile/metrics frames; DOT, table normalization and exact backend semantics |
| Database Observability | dbo11y.rs | Fixed plugin routes; exact normalized response, pagination and filters |
| Agent Observability | agento11y.rs | Read-only variants of eight tools; evaluation/experiment/test-suite write branches and full filtering not exposed |
| Notebooks, provisioning | notebooks.rs, render.rs | CRUD, search, validation and PDF; complete notebook schema and live rendering/validation parity |
| Panel/image and notebook/PDF rendering | render.rs | Stored resources only; provisioning/Explore rendering, full-page modes and configurable renderer timeout pending |
| Incidents | incident.rs | Same-origin RPC and confirmed changes; exact field and multi-step response parity and live provider acceptance |
| Plugins | plugin_catalog.rs, admin.rs | Public anonymous search, version discovery, confirmed install; catalog/live install verification pending |
| InfluxDB, Elasticsearch/OpenSearch | search_backends.rs | Restricted InfluxQL reads and configured-index Lucene; Flux, arbitrary DSL and complete normalization pending |
| SQL | sql.rs | PostgreSQL, MySQL and MSSQL metadata and restricted SELECT projection; other engines, macros, template variables and general SQL grammar pending |
| Documentation | docs.rs | Canonical anonymous Markdown reads and lexical index search; upstream TF-IDF/cleanup and live fetch acceptance pending |
| Examples, Alloy configuration, Asserts, stored panel execution | helpers.rs | Bounded subset; full validation, examples/hints parity and arbitrary panel datasource support pending |

## Final tool-name coverage and remaining behavior differences

| Upstream area | Rust owner | Remaining compatibility work |
| --- | --- | --- |
| OnCall (8 tools) | oncall.rs | Public API through an authenticated, same-origin discovered endpoint only. Cross-origin deployment and OBO are not implemented. Separate trusted account configuration is required before forwarding any credential to another origin. Bounded single-page results and safe projections omit raw alert payloads. |
| Grafana Assistant | assistant.rs | Same-origin SSE JSON-RPC A2A, bounded terminal-state parser and explicit confirmation. No automatic retry or guaranteed remote cancellation. Partial results are not returned as completed answers. |
| Grafana API Request | api_request.rs | GET allowlist for health, organization, folder and datasource metadata; no arbitrary paths, custom headers, body or full jq. Exact successful HTTP status and limited field selection. |
| Grafana App | app.rs, app.html | Actual MCP resource, host capability negotiation and bounded native frame viewer for Prometheus and Loki. No arbitrary tool dispatch, upstream renderer, trace waterfall, or other sources. Modern per-request MCP capability declaration is required on the stateless runtime; browser-host and Gateway acceptance remain separate. |

## Differences required by Briareus

- Selected provider account, shared Rust HTTP transport, TLS/redirect
  policy, private MCP runtime, auditing, and Valkey discovery.
- Mutations require explicit confirmation; force-overwrite is rejected.
  Native v2 reads and writes preserve resourceVersion and native layout.
  Classic full saves reject v2 dashboards; full v2 replacement requires
  overwrite, confirmation and an explicit matching expectedResourceVersion.
  Create is POST-only.
- Query outputs include native Grafana data frames, tabular conversions or
  bounded provider-specific projections. Embedded query errors are rejected
  without disclosing their bodies. Result bounds do not guarantee low
  provider-side query cost. Use least-privilege read-only database credentials
  even for restricted SQL; database views and server-side behavior are outside
  the Hand's control.
- No feature environment variable controls tool permissions. Control Panel
  persists category and write policies with revision-checked updates. The Hand
  lists all tools and reads policy for every invocation, rejects unavailable
  policy, and audits denied calls. Core read groups are enabled; optional
  groups and mutations are disabled by default. In-flight calls are not
  canceled by a later policy update. No extra database or provider container.
- Synthetic tests cover registration, strict MCP object output schemas, resource negotiation and the implemented fixture paths; they
  do not prove upstream parity, real credentials or live provider acceptance.
  Public documentation/catalog parsing and validation are unit/fixture tested;
  live public fetches are not covered by the synthetic integration suite.

## Source provenance

The source archives are development references, not extra Git checkouts or
production dependencies. In addition to the pinned upstream above, the
implementation references [incident-go](https://github.com/grafana/incident-go)
at revision `c21f107e4c42` and
[mcp-doc-server v1.0.0](https://github.com/grafana/mcp-doc-server/tree/v1.0.0);
both source archives carry Apache-2.0 licenses. The public OnCall API contract is also based on [amixr-api-go-client v0.0.34](https://github.com/grafana/amixr-api-go-client/tree/v0.0.34), as pinned by upstream. Their Go SDKs are not
compiled or shipped. The bundled `src/datasource_schemas.json` combines all
63 upstream JSON schema objects without changing their field definitions,
from `tools/datasource_schemas/*_schema.json`. The query examples and TraceQL
reference in `src/query_examples.json` and `src/traceql_docs.json` derive
from the pinned upstream. Schema guidance and writes omit credentials and
credential-forwarding fields; updates to credential-bearing connection
settings remain operator-only in Grafana.
