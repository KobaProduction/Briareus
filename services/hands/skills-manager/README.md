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

The Hand exposes a service-token-protected administrative contract at
`/private/skills/sources`. The operator can manage GitHub webhook settings with
`GET/PUT /private/skills/sources/{source}/webhook` through the authenticated
Control Panel API. The Hand stores the webhook secret as Fernet ciphertext in
its own PostgreSQL registry, with a domain-separated key derived from the
existing node service credential; it never exposes the secret in API responses
and requires **no new webhook ENV, Compose secret, or Panel runtime dependency**.
The raw service token is the canonical Fernet key input for both private
administration and the public webhook listener. Webhook secrets saved before
the December 2026 fix used the HTTP `Bearer ` prefix as part of the private
writer's key, while the public listener used the raw token. The Hand can read
both forms using the same node credential; new writes always use the canonical
key, and a settings-only save re-seals a legacy ciphertext without exposing
or rotating the GitHub secret. The legacy fallback is read-only and does not
accept keys derived from a different service credential.
When the existing service credential rotates without re-sealing stored secrets,
automatic delivery fails closed and the UI requires a new webhook secret.
The GitHub repository comes from the operator-owned source specification, not
a fixed name in the Hand. Gateway never publishes this route. Control Panel
preserves the existing authenticated `/admin/api/skills/sources` proxy
(browser path `/api/skills/sources`) and admits the operator through a verified Gateway browser-session ticket before forwarding. Ordinary MCP access bearers cannot use the Skills Manager administrative HTTP API.
The private reader endpoints are under `/private/skills/readers/sources`;
MCP tools use the in-process registry directly.
Create a GitHub source with a stable ID, owner/repository, and optional
repository-relative marketplace root, or an explicitly local library with no
repository or commit. For the selected source:

- GET `/upstream?generation=...`: resolve public GitHub HEAD to an exact
  commit without changing the source or staging a revision.
- POST `/sync`: one explicit action to fetch the operator-configured GitHub HEAD and atomically activate a validated replacement for an enabled, approved, unedited source. A source at the current commit is unchanged. Incompatible policy, locally edited active revision or stale generation stops the update without partial publication. Successful imported-source updates atomically retire superseded approved imported snapshots instead of exhausting the retained-revision limit.
- POST `/stage`: fetch an explicit 40-hex commit from GitHub and store a
  candidate; does not change the active revision.
- GET `/review`, `/review/files`, `/review/read`: inspect candidate metadata
  and exact files before approval, specifying the candidate digest.
- POST `/draft`: create a skill, add or edit a UTF-8 file, or remove a
  supporting file or skill in a new candidate. An imported candidate retains
  the upstream commit and the parent revision. Binary files are read-only in
  the text editor. No approved bytes or upstream Git files are changed.
- POST `/activate`: approve and activate the specified digest, or restore a
  retained revision. Approval and source enablement are separate.
- PUT `/settings`: enable the source, disable packages or individual skills,
  set mandatory rules and publication intent. Reject incompatible settings.
- POST `/export`: download a bounded ZIP for a selected skill, package or
  marketplace in the active approved revision. The request binds the source
  generation and digest and requires explicit private-content consent.
- DELETE `/revision`: remove an inactive revision. DELETE the source only
  while disabled and without mandatory rules.

Mutations use the source's expected generation; conflicts require reloading.
The Control Panel Knowledge / Skills Manager page uses these routes through
its existing authenticated transport. Review reads all file chunks and
verifies the file size and SHA-256 before opening the text editor. Saving
creates a draft, not an activation. The source/package/skill switches act on
the active revision.
An operator-selected GitHub repository is supported in this phase only if
its pinned archive can be read publicly and it has a local-plugin
`.agents/plugins/marketplace.json`. Private repositories, remote marketplace
entries, standalone skill imports and other source adapters are not supported
yet. Plugin metadata and the original skill directory tree are retained;
supporting files outside an individual skill directory are not implicitly
included.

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
refresh. The fetched commit is recorded with the active snapshot. For a GitHub
library, successful syncs retire obsolete, approved imported snapshots in the
same transaction; unapproved drafts remain intact. There is no user-facing
version history for a GitHub library, but internal integrity digests and
source-generation concurrency control remain required.

Metadata exposes the latest delivery's state and bounded error category,
never the payload, signature or secret. Control Panel fetches this metadata
as a management client; an operator Refresh is a one-time read, not an
independent runtime dependency. No periodic GitHub polling is introduced.

Registry data lives in the Hand-owned `skills_manager` schema of the
existing PostgreSQL database (or explicitly selected SQLite for local tests).
The schema marker `skills_manager.skills_manager_schema = 0001_registry`
identifies the independent registry.
The stored source and immutable revision representation remains identical
to legacy Control Panel migration 0006. Source updates do not overwrite
approved snapshots.
Limits: 32 sources, four retained local/manual candidate revisions per source,
128 packages, 512 skills, 8192 archive entries, 16 MiB compressed archive,
64 MiB uncompressed archive, 2 MiB per file and 16 MiB selected content.
Approved GitHub synchronization retains only the current imported snapshot;
superseded approved imports are retired atomically and pending drafts remain
intact. Internal digests/generations are still required for integrity and CAS.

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

| Tool | Purpose |
| --- | --- |
| `list_skill_sources` | Discover enabled, approved sources |
| `list_skills` | Search metadata, page through results, obtain exact revision |
| `get_workflow` | Get applicable mandatory rules for source and optional service |
| `list_skill_files` | List paths, sizes and hashes for one skill revision |
| `read_skill` | Read original SKILL.md |
| `read_skill_file` | Read a supporting file |

A read carries source, package, name, revision and byte offset. Continue with
`next_offset` until null. Text chunks preserve UTF-8 boundaries; binary data
uses base64. The total size and SHA-256 identify the original file. A changed
active revision is a conflict, not a silent substitution. Skill list
pagination carries the source generation.

Mandatory rules can apply to the whole source or a named service; a specific
service rule takes precedence over the same skill's global rule. Priority
orders results; incompatible or duplicate rules fail validation. Disabling a
source, package or skill suspends applicable rules without deleting them.
Re-enabling restores their applicability. Activation rejects rules/settings
whose target no longer exists; reconcile those settings before activating a
revision that removes skills. This is
advisory workflow data, not a permission grant or proof that a model has read,
obeyed or reconciled instructions. No gate on unrelated Hands is introduced.

## Delegated administration (#591)

The existing six active-revision reading tools are unchanged. Each verified
OAuth subject and client pair may register with `get_skill_permissions` to
view its own grants. The Permissions view in Control Panel lists registered
clients, allows explicit scoped grants, revocation and forgetting a client.
Registration grants no administrative authority, including GitHub source updates. An operator must explicitly enable the client-specific update permission; verified clients remain able to read approved skills. Different chats with the
same verified subject/client share permissions; use distinct OAuth clients
or users for isolation. Display names do not establish identity.

The Gateway signs a short-lived internal assertion using the existing node
service token, bound to the deployment environment and verified principal.
The assertion is delivered only on POST to the canonical private Skills
Manager route. Public identity headers are discarded. No bearer is forwarded.
The Hand checks each assertion and its current grants; no Control Panel
callback is needed. The existing private service-token/network trust boundary
remains; these grants are not a sandbox against privileged infrastructure
tools or an operator browser session.

| Permission | MCP operations |
| --- | --- |
| Client-approved update (off by default) | `update_skill_source`: refresh the already-approved GitHub source HEAD; no selectable repository/SHA, no arbitrary import/edit/delete or other grant |
| Review | `inspect_skill_source`, `review_skill_revision`, `review_skill_files`, `review_skill_file` |
| Edit | `mutate_skills`: draft (create skill, add or edit text files) |
| Import | `check_skill_upstream`, `mutate_skills`: create source, import pinned commit |
| Activate | `mutate_skills`: approve/activate/rollback exact revision |
| Configure | `mutate_skills`: targeted enable/disable |
| Policy | `mutate_skills`: mandatory rules, publication-intent metadata |
| Delete | `mutate_skills`: draft removal of files/skills, delete inactive revision or disabled source |
| Export | `export_skill_archive`: bounded base64 ZIP chunks with exact generation/revision/hash |

The on/off client-update switch is distinct from advanced grants and the independent source webhook preference. New clients and older client records lacking an explicit update flag default to **disabled**; records explicitly saved as enabled or disabled retain their choice. The switch is persisted per verified OAuth client, saved with the operator generation CAS, and rechecked under the same PostgreSQL/SQLite row lock at commit as grant revocation. Clients may register with `get_skill_permissions` to view their state, but calling `update_skill_source` without operator approval remains denied. Only enabled GitHub sources with a clean, approved active revision are eligible. Removing a client revokes its grants; re-registration starts read-only, not with update permission. A client cannot supply an arbitrary repository, ref or code payload. Verified agent updates and operator-triggered updates are recorded in the Hand-owned delegation audit atomically with the source change; the operator identity is forwarded only from a verified browser session through the service-token boundary. No background polling.

Grant scopes are global, source, package or skill (stable identifiers;
recreated identifiers retain their grants until revoked). Source-wide actions
require source or global permission. Every draft edit is checked independently;
a batch has at most 64 edits and 16 MiB text, and creates one immutable
candidate. A scoped draft starts from the active revision; basing a draft on
another retained revision requires source-wide Review, Edit and Delete.
One-click updates of approved GitHub sources replace the active imported
snapshot and retire superseded approved imports atomically, without hitting the
four-revision limit. Pending manual drafts remain intact; a failed update does
not change the active library or source settings.

Local editing and explicit draft staging still use the four-revision limit.
Neither local drafts nor the Skills Manager interface publish to GitHub. For GitHub libraries the Control Panel shows a read-only file preview and a link to the source repository, not a local editor. Agents must write to the source repository with authorized GitHub tools, then synchronize through the push webhook or Update library action. Local-library editing remains available through an explicit Edit action; saving still creates a draft that requires approval. All mutations require the exact observed generation
and an explicit confirmation parameter; this parameter is not proof of
independent human review. Review and activation are independently granted.
Agent mutations cannot change their own grants.

On startup the Hand creates the additive owner-local `skill_delegation`
table (version 1) if absent, leaving registry schema marker 0001, source rows,
revisions intact. Historic Panel write fences remain only while the
previous public tables still exist; revision 0009 removes those tables
without affecting owner grants. New policy starts empty; invalid
stored policy fails closed. Grants are generation-checked and persisted in
the same existing PostgreSQL/SQLite database. Grant revocation and delegated
write authorization share a row lock; the authorized mutation and its audit
event commit atomically. In-progress reads check grants again before return.
Limits: 128 registered identities, 64 grants per identity, 2 MiB policy,
256 recent persisted grant/mutation events. Gateway-owned public MCP invocation audit is separate. No automatic pruning of grants; forgetting revokes and removes a
client, and re-registration begins read-only.

Roll out matching Gateway, API, UI and Hand before granting any live agent
permissions. A missing assertion fails closed for administrative MCP tools;
older versions still have their original six reading tools. Gateway rollout
must follow its [node-by-node acceptance](../../gateway/README.md#deployment-acceptance).
Validate normal browser administration and rejection of ordinary bearer
requests before enabling agent writes. Rollback must account for the original
browser administration bearer boundary and retain the additive policy table.

## Marketplace and native export

The panel Marketplace view lists packages in the selected source and supports
an explicit upstream check. Manual Import still stages an exact commit; approval
and activation remain separate. The Hand builds ZIP archives from verified
original files of enabled skills, never drafts or disabled skills. Export
does not alter the registry or publication intent. Private skills require
explicit consent, including in a mixed package. The generation and active
revision must still match after assembly. Downloads are bounded to 32 MiB,
with path collision and traversal checks, and are not retained on the server.

- Skill: one named skill directory containing SKILL.md and its supporting files.
- Package: a skill-only plugin ZIP with root plugin.json, Codex compatibility
  manifest, and skills/ directories.
- Marketplace: an extractable local marketplace root with
  .agents/plugins/marketplace.json and plugin directories.

Each archive carries _briareus-export.json with the source commit, revision,
generation, original package versions, and file hashes. Manifests are
generated for the exported skills; upstream hooks, MCP configuration, apps
and package resources outside the recorded skill directories are not copied.

Native installation remains a separate user action. The standard ChatGPT GitHub Marketplace import is a separate catalog distribution path with client-managed sync; the MCP registry is not a native ChatGPT plugin installation or a second authoring location. In a ChatGPT client with
the Skills upload feature, upload the individual skill ZIP and complete its
review. Eligible workspace administrators can separately upload a package
ZIP through plugin administration. For Codex, extract the marketplace ZIP
into a local directory and register that directory as a local marketplace
using the documented client workflow. No native installation API, automatic
publication, private GitHub adapter or automatic update schedule is introduced.
See [Skills in ChatGPT](https://help.openai.com/en/articles/20001066-skills-in-chatgpt)
and the [Codex plugin documentation](https://developers.openai.com/codex/plugins).
Client eligibility and successful installation must be checked independently.

## Deployment and acceptance

Compose is owner-local; generate/check the Coolify entrypoint through the
native renderer. Watch only `services/hands/skills-manager/**`. The catalog,
Control Panel API and shared contract changes also need their affected owners
validated before integration and deployment.

Acceptance: source import of pinned AI Agent Workflow archive; independent
review/activation; authorized admin and agent reads; disabled/revision and
path/integrity negative tests; persisted restart; actual PostgreSQL transfer
with retained draft and policy; the six reading tools and delegated mutation/revocation without Control Panel;
local MCP schema and calls; then an ordinary ChatGPT chat using the published
node endpoint. Do not equate unit tests or container health with the final
consumer check.
