# Skills Manager Hand

Native Rust Skills Manager (issues #563, #587, #591). The Hand owns domain logic,
persistence, and private administration; the panel is a management client.
Source presence does not certify deployment or migration acceptance.

## Ownership and access

Gateway owns public OIDC authorization. Public resource path is
`/knowledge/skills-manager/mcp`; the Hand listens privately at
`http://skills-manager-mcp-hand:8000/mcp`. The Hand uses the existing node PostgreSQL connection settings and
the node service token for private management. Discovery remains in Valkey;
audit delivery is asynchronous and best effort. No registry operation reads
Control Panel API, and audit delivery failure does not block MCP.
The Hand has no repository credential, workspace mount or skill execution
facility. All current access requires existing node authorization; a skill's
public flag is publication intent, not an anonymous access grant.

## Operator lifecycle

Skills Manager is a **read-only MCP registry for agents**. All skill authoring
happens upstream in the existing GitHub repository, never in the Hand, the
Control Panel, or an agent-facing MCP mutation tool.

The Hand stores only the latest approved GitHub snapshot after each successful
refresh, replacing historical imported snapshots and obsolete local drafts
in the same transaction. The internal digest/generation are still needed to
prevent mixed reads during concurrent updates, not to expose versions.

The Hand exposes a service-token-protected administrative contract under
`/private/skills/sources`. The authenticated Control Panel API proxies only:

- `GET/POST /private/skills/sources`: list or register a public GitHub
  repository (stable ID and optional marketplace root); new local sources
  are rejected, but existing local sources and their data remain intact.
- `GET /private/skills/sources/{source}`: read exact source state.
- `POST /private/skills/sources/{source}/import`: fetch the configured
  GitHub HEAD and import a validated, approved and enabled snapshot in one
  owner transaction. Registration and import are separate recoverable HTTP
  operations: an interrupted import leaves a visible unimported source.
- `POST /private/skills/sources/{source}/sync`: atomically refresh an
  approved, enabled GitHub source. The verified browser operator identity
  is attached by Control Panel API, not sent by the browser.
- `PUT /private/skills/sources/{source}/visibility`: change **only**
  source, package or skill enabled state using an exact source generation.
  The server verifies package/skill membership and preserves legacy
  mandatory/public metadata; stale writes fail closed.
- `GET /private/skills/sources/{source}/review[/files|/read]`: read
  approved active content in the operator UI without altering it.
- `GET/PUT /private/skills/sources/{source}/polling`: configure independent
  periodic checks (default 60 minutes, 5–10080 valid, 0 disables) and view
  only the most recent check result. The schedule persists in Hand-owned
  PostgreSQL and does not require the Panel or webhook secret.
- `GET/PUT /private/skills/sources/{source}/webhook`: update signed GitHub
  webhook configuration and write-only signing secret.

Drafting, manual version activation, ad hoc policy mutation, delegated agent
permissions, source deletion, ZIP export and manual pinned-commit staging
are no longer HTTP/MCP administration surfaces. Legacy records remain intact until the first successful GitHub sync, which
retains only the current snapshot. Back up the owner database before rollout.
The Hand may retain internal revision and audit representations without
publishing a history/editor interface. Only the five approved active-read
MCP tools are advertised or callable.

An operator-selected GitHub repository must be public and contain a valid
local-plugin `.agents/plugins/marketplace.json`. Private repositories,
remote marketplace entries and standalone imports are not yet supported.
The Hand has no GitHub write credential, workspace mount or skill execution
facility. Content is read as data, never executed or treated as authority.

The complete authenticated management path is forwarded using the existing
node service token. Ordinary external MCP access bearers cannot use the
private administration API. The encryption key for stored webhook secrets
is derived from the raw node service token; the legacy Bearer-prefixed key
is accepted for reading old ciphertext only, and writes re-seal with the
canonical key. No separate secret or control-panel runtime dependency exists.


### GitHub webhook lifecycle

For a GitHub library, open Control Panel → Skills Manager →
**Library → Library settings**. The explicit **Automatically update library**
switch defaults to **on** for a new configuration; an existing saved operator
choice is preserved. Specify the branch and create or paste a fresh signing
secret, then save. The switch is persisted independently of whether the
library is currently ready. The `auto_update_enabled` field exposes the
operator's saved preference, `ready` means the library is enabled with
an approved unedited active revision, and `enabled` is the effective
runtime state (preference + readiness + decryptable secret). A temporarily
unready library never queues pushes; it can become effective without
resaving when its approved source becomes ready. The repository is inherited
from the library; no extra repository or GitHub Actions path is required.
The stored secret is never returned to the browser: only a newly generated,
unsaved value can be copied, and the operator may instead enter a replacement.
Saving or switching libraries clears the secret draft without revealing
stored bytes.

The Control Panel renders the **complete HTTPS Payload URL** from the same
source as the **Connections** screen: the discovered Skills Manager MCP path
and the validated `node.origin` in the authenticated Control Panel bootstrap,
obtained from Gateway public-origin metadata rather than the browser's
`location.origin` or the Coolify admin hostname. It changes the final `/mcp` path
to `/webhooks/github/{source}` using the already-selected library ID. No Coolify
URL variable, private Hand address, editable hostname, or separate webhook
domain is used in the UI. The URL is non-editable text with a Copy button.

The Skills Manager Compose owner adds a higher-priority Traefik HTTPS
path-prefix router for `/knowledge/skills-manager/webhooks/github/` on the
existing public origin, forwarding **only** to the independent webhook
listener on port 8001. That router takes precedence over the Gateway generic
root router; Gateway code is unchanged. The route does not expose the private
MCP/admin port 8000, and the Hand still rejects unsigned or wrong-repository
GitHub deliveries. Confirm the live proxy route and TLS after deployment;
computing a URL does not itself prove public reachability.
In GitHub repository Settings → Webhooks select `application/json`, enable
TLS verification and select **Pushes**. This separate ingress routes only to
the webhook-only listener on port 8001; the private MCP/admin port 8000 stays
unpublished.

Skills Manager runs two independent HTTP listeners within its own process:
port 8000 for its existing private MCP and operator API, and port 8001 for
**only** the webhook receiver. The independent public HTTPS ingress must route
only to port 8001; do not publish port 8000 or any `/private/skills/*` route.
Gateway has no special webhook handler and does not proxy webhook traffic.
No new independent runtime container or database is introduced.
The Hand verifies GitHub's raw-body
`X-Hub-Signature-256` before reading event contents. It accepts only push
events to the configured branch and existing repository; other event types
are ignored. A signed `ping` is acknowledged with HTTP 200 when
the source has a configured, decryptable secret, even if automatic updates
are disabled; that check does not enable any updates. A signed `push`
for a disabled webhook returns HTTP 409 without queuing an update.
For a **known source with no saved secret**, HTTP 409 returns a JSON
`webhook_secret_not_configured` error and a diagnostic message; genuinely
unknown sources still return HTTP 404. Signature mismatches produce HTTP
401 `webhook_signature_invalid`. A valid signed push while the explicit
switch is off produces HTTP 409 `webhook_auto_update_disabled`; a switch
that is on while the library is not ready produces HTTP 409
`webhook_source_not_ready`. An unreadable stored secret produces HTTP 503
`webhook_secret_unreadable`. These responses include JSON `code` and
`message`, without exposing the secret or raw payload. The saved
`auto_update_enabled`, effective `enabled`, `ready`, `configured` and
`needs_rekey` flags distinguish these states through the authenticated
operator API. Authenticated writes and public deliveries have separate
authorization boundaries.

An authenticated delivery is persisted before returning HTTP 202. The
owner-local worker retries transient failures and safely reclaims interrupted
leases without Control Panel or external polling. On a signed push to the configured branch, the Hand refreshes that branch's
current HEAD using the existing atomic update logic. If the repository
subsequently pushes another commit, its own push event enqueues a further
refresh. The fetched commit is recorded with the active snapshot. For a GitHub library, successful syncs replace the previous snapshot and
remove obsolete imports and old drafts in the same transaction. There is no user-facing
version history for a GitHub library, but internal integrity digests and
source-generation concurrency control remain required.

Metadata exposes the latest delivery state and bounded error category,
never the payload, signature or secret. Control Panel fetches this metadata
as a management client; an operator Refresh is a one-time read, not an
independent runtime dependency. No Control Panel polling is introduced; the Hand independently checks each
enabled imported GitHub library at the configured interval. Missing webhook
events are repaired by the next successful interval check.

Registry data lives in the Hand-owned `skills_manager` schema of the
existing PostgreSQL database (or explicitly selected SQLite for local tests).
The schema marker `skills_manager.skills_manager_schema = 0001_registry`
identifies the independent registry.
The storage format remains compatible with legacy Control Panel migration
0006. A successful GitHub sync replaces the active snapshot atomically.
Limits: 32 sources, one active GitHub snapshot per source after sync,
128 packages, 512 skills, 8192 archive entries, 16 MiB compressed archive,
64 MiB uncompressed archive, 2 MiB per file and 16 MiB selected content.
Legacy drafts are retired with superseded revisions after a successful GitHub
sync. Internal digests/generations are retained only for integrity and CAS.

## Existing registry cutover

Reuse the existing node PostgreSQL connection settings:
`POSTGRES_HOST`, `POSTGRES_PORT`, `POSTGRES_DATABASE`, `POSTGRES_USERNAME`
and `POSTGRES_PASSWORD`. Coolify supplies the password through the same
protected environment shared-variable reference as Control Panel API.
Do not create a separate database, login, password or PostgreSQL service.
Schema separation defines domain ownership, not a separate database
permission boundary for the shared credential.

1. Before publication, verify the existing registry, a recoverable PostgreSQL
   backup, the deployed node's settings, and the saved runtime-only reference
   to the common password. Preserve the existing Control Panel encryption key.
2. On normal Hand startup the fixed `skills_manager` search path and a
   transaction-scoped PostgreSQL advisory lock select the independent schema.
   If absent, the Hand creates it and copies the legacy
   `public.skill_sources` and `public.skill_revisions` in one transaction.
   Legacy writers are serialized with table locks. The transaction verifies
   each source, generation, active revision, retained draft, snapshot digest
   and file hash before committing. A pair of statement-level write guards
   on the old tables prevents stale Control Panel versions from modifying
   them after the cutover. Old rows remain readable for recovery. A genuinely
   fresh database initializes an empty registry; incomplete legacy schema,
   invalid data or an unexpected existing owner schema fails closed.
3. On subsequent startup the Hand validates the owner schema without
   consulting legacy rows. It never silently reimports or resets them.
   The new Control Panel proxy forwards management calls to the new Hand.
   During a rolling upgrade the old management path may be temporarily
   unavailable; never fall back to writing the legacy registry.
4. Verify the transferred inventory and exact active revision, settings and
   retained files. Verify authenticated MCP and management calls, and
   independence from Control Panel on an isolated integration fixture.
   Reconcile all affected deployed resources. Preserve the old tables and
   backup until explicit retirement. On a node where Panel migration
   `0009_retire_panel_compat` has completed, the old public tables and their
   attached write guards are gone; owner schemas and revisions remain active.

Rolling back images does not undo the transfer or remove the write guards.
After new writes, a rollback requires reviewed recovery of the new registry
and a coordinated reverse transfer before reopening the old writer.
Never remove the guards while the new registry accepts writes.

SQLite is explicitly selected with `SKILLS_DATABASE_BACKEND=sqlite` and
`SKILLS_SQLITE_PATH`. Initialize a local fixture with `--init-empty`, or
transfer a legacy SQLite fixture with `--migrate-legacy` and
`SKILLS_LEGACY_SQLITE_PATH`. PostgreSQL requires no additional migration
credentials or manual initialization.

## Agent tools

These are the **only five published MCP tools**:

| Tool | Purpose |
| --- | --- |
| `list_skill_sources` | Discover enabled, approved libraries |
| `list_skills` | Search skill metadata with generation-bound pagination |
| `list_skill_files` | List exact file paths, sizes and hashes for one approved skill |
| `read_skill` | Read the original SKILL.md, with revision-bound chunks |
| `read_skill_file` | Read an exact supporting file, with offsets and integrity hash |

Every read uses current enabled source/package/skill state and the exact
active revision. Reads have bounded offsets, SHA-256 metadata, UTF-8/base64
encoding and `next_offset`; clients continue until null. Changed or
unapproved content is never silently served. The Hand does not execute
imported instructions, install native ChatGPT plugins or grant privileges.

Previous public editing, policy, review, import, approval, update, permissions and
ZIP-export tool names have been removed from the MCP router. Cached calls
to those names are rejected even with fabricated OAuth headers. No client
registration or permission-control tab is required to read approved skills.
Internal retained policy/draft tables are preserved for migration safety,
but their mutating routes are not reachable through the public MCP or
private operator API.


## Deployment and acceptance

Compose is owner-local; generate/check the Coolify entrypoint through the
native renderer. Watch only `services/hands/skills-manager/**`. The catalog,
Control Panel API and shared contract changes also need their affected owners
validated before integration and deployment.

Acceptance: single-step GitHub source import with approved/enabled active
snapshot, exact generation/visibility checks, enabled/disabled reads,
webhook signature and background sync, rejection of the nine retired MCP names
and private editing/delegation routes, retained SQLite/PostgreSQL historical
records, restart, source-independent operation, five MCP reads, and an
authenticated real-client consumer check. Do not equate unit tests or container health with the final
consumer check.
