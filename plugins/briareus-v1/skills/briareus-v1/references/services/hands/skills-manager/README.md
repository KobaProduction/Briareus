# Briareus V1 / Skills Manager Hand

Independent Rust MCP catalog for GitHub-authored agent workflows. The Hand
owns the `skills_manager` schema in the existing PostgreSQL database and
runs without Control Panel UI/API. Public Gateway transport path:
`/knowledge/skills-manager/mcp`, private Hand port 8000. Signed GitHub webhook
traffic alone reaches the separate port 8001 through its dedicated HTTPS
router. **Never publish private administrative endpoints on port 8000.**

## Current-only architecture

The only authoritative content is the **latest validated GitHub commit** of
each imported source. Each source row contains its current content tree,
digest, generation and enablement flags. There is no editor, historical
revision table, draft, policy, delegated grant, package export, local source
creation or skill publication flow. GitHub retains authoring and history.
The digest prevents stale MCP chunks; it does not represent a selectable
version. The Hand never executes the source material.

### Private operator API

A service-token-protected endpoint under `/private/skills/sources` is used
by the authenticated Control Panel proxy only:

- `GET/POST /private/skills/sources` — list sources or register public GitHub
  `owner/repo` with local `.agents/plugins/marketplace.json`.
- `GET /private/skills/sources/{source}` — active source state.
- `POST .../{source}/import` — fetch and activate first GitHub HEAD.
- `POST .../{source}/sync` — compare the configured branch and atomically
  replace current content if changed.
- `PUT .../{source}/visibility` — change only source, package or skill enabled
  status using an exact source generation. Stale writes return 409.
- `GET .../{source}/review`, `/review/files`, `/review/read` — read the active
  content for the Control Panel without enabling disabled content.
- `GET/PUT .../{source}/polling` — interval (default 60 minutes; 5–10080
  supported; 0 disables), latest status and last check time.
- `GET/PUT .../{source}/webhook` — branch, signed push switch and write-only
  GitHub signature secret. Existing saved secrets are never returned.

Private mutations require the authenticated operator route. Public MCP OAuth
cannot invoke any of these private URLs. `tools/list` publishes **five**
read-only names: `list_skill_sources`, `list_skills`, `list_skill_files`,
`read_skill`, `read_skill_file`. Cached retired mutation names fail closed.

### Synchronization

On a valid GitHub `push` for the configured branch, the Hand verifies
`X-Hub-Signature-256` over raw bytes, persists the delivery for bounded
retry and updates to branch HEAD. Signed `ping` returns 200. Missing secret,
disabled push updates, or unready source return explicit errors; invalid
signatures return 401. Secret changes never expose stored ciphertext/plaintext.

Independently, the internal worker checks each enabled imported GitHub source
at its configured interval, **without any webhook secret or Control Panel**.
The poller's persistent lease prevents duplicated work across workers.
Failures retry after five minutes. A valid unchanged commit does not replace
content. New content is validated and committed atomically; failures preserve
the previous active content. Enablement for removed package/skill IDs is
pruned, and newly imported skills default to enabled. Source disablement
blocks automatic updates until re-enabled.

Only publicly accessible GitHub repositories with local plugin manifests are
supported. The Hand does not store a GitHub write credential, mount a
repository checkout or execute imported scripts.

## Existing registry cutover

The owner uses the existing node PostgreSQL connection settings and fixed
`skills_manager` schema. Source format `0002_current` stores one current
content record **in** `skill_sources`; there is no `skill_revisions` table.
At startup, an exclusive advisory-lock transaction upgrades `0001_registry`
once: it copies only valid current unedited GitHub contents into their
source rows, normalizes enablement settings, removes local sources and then
drops `skill_revisions` and `skill_delegation`. A locally edited active source
becomes unimported and can be reimported from GitHub. No old `public.*`
Control Panel registry is read or restored. Existing webhook and polling
settings remain attached to retained GitHub sources. An unsupported or
corrupt schema fails closed instead of silently resetting data.

**Operator decision:** apply this one-way cleanup and ordinary `v1` Auto
Deploy without creating backup archives. Do not initialize a fresh empty
schema over an existing owner database. SQLite is for explicit local fixtures
with `SKILLS_DATABASE_BACKEND=sqlite`, `SKILLS_SQLITE_PATH` and `--init-empty`.
The `--migrate-legacy` command has been deleted.

## Validation

The native quality gate covers Rust/TypeScript/HTTP contracts. Acceptance
also requires a running PostgreSQL schema upgrade, saved webhook/polling
settings, signed push processing, interval reconciliation and authenticated
MCP reads on the deployed node. Source tests and container health alone do
not establish that production acceptance.

## GitHub synchronization telemetry (OTLP)

The Skills Manager Hand uses the **same bounded OTLP exporters** as its public
MCP read tools (`OTEL_ENDPOINT`, `OTEL_BEARER_TOKEN`,
`OTEL_METRIC_EXPORT_INTERVAL_MS`). No second collector, database-backed action
history or Panel runtime is involved. If OTLP is disabled, background failures
are still written to container stderr with fixed, nonsensitive categories.

Every actual GitHub attempt (first import, manual sync, signed webhook worker,
periodic reconciliation) emits a `skills.sync` trace, `skills.sync.attempts`
counter and `skills.sync.duration` histogram (seconds). Labels are bounded:
`skills.source` (a validated source slug, at most 32 registered libraries),
`skills.trigger` (`import`, `manual`, `webhook`, `poll`),
`skills.result` (`updated`, `unchanged`, `failed`), `skills.phase`
(`admission`, `configuration`, `fetch_head`, `fetch_archive`, `persist`) and
`skills.error.category` (fixed enum, `none` on success). No GitHub URLs, commit
IDs, webhook bodies, user identities, secrets or skill content are exported.
Updated and failed attempts emit correlated INFO/ERROR OTLP diagnostics;
unchanged HEADs produce metric and trace only, without routine logs.

Additional instruments:

| Metric | Meaning |
| --- | --- |
| `skills.sync.last_attempt_unix` | Time of last completed update attempt per source. |
| `skills.sync.last_verified_unix` | Most recent successful GitHub HEAD check in this process, independent of whether bytes changed. |
| `skills.sync.last_applied_unix` | Most recent replacement of local content in this process. |
| `skills.webhook.admissions` | Signed webhook ingress outcomes, including ping/queued/ignored/rejected; accepted `202` **does not mean synchronized**. |
| `skills.webhook.queue_pending` | Current durable pending/processing delivery backlog. |
| `skills.sync.worker_heartbeat_unix` | Last poll/webhook worker cycle, regardless of traffic. |
| `skills.sync.worker_errors` | Claim, queue, finalization and inventory failures by fixed stage. |
| `skills.poll.last_checked_unix` | Last finalized periodic attempt from PostgreSQL. |
| `skills.poll.last_success_unix` | Last successful periodic GitHub check, persisted across restarts. |
| `skills.poll.success_age` | Elapsed seconds since last successful periodic check; zero means no known success, use `stale` as the alert signal. |
| `skills.poll.interval` | Effective configured interval in seconds (`0` means polling disabled). |
| `skills.poll.stale` | `1` when an enabled, scheduled source has no successful check or exceeds two intervals plus five minutes. |

Alert on `skills.poll.stale == 1` for any scheduled source, **or** a missing
`skills.sync.worker_heartbeat_unix` update for more than two minutes. Track
sustained `skills.sync.attempts{skills.result="failed"}` and a growing webhook
queue. A background failure in the source inventory or poll lease claim also
produces a worker error; the worker does not silently disappear. The first
stale/recovered transition produces a bounded WARN/INFO diagnostic, rather
than an event every 30 seconds. Distinguish stale from `OTLP_ENDPOINT` being
disabled, collector outage, or a deliberately disabled polling interval.

A live integration must confirm metrics, traces and diagnostic delivery at
the configured collector. The native test uses a disposable loopback OTLP
HTTP receiver and verifies all three protocols without a production account.
