# Skills Manager Hand

Native Rust Skills Manager for issue #563. The Hand owns domain logic,
persistence, and private administration; the panel is a management client.
Source presence does not certify deployment or migration acceptance.

## Ownership and access

Gateway owns public OIDC authorization. Public resource path is
`/knowledge/skills-manager/mcp`; the Hand listens privately at
`http://skills-manager-mcp-hand:8000/mcp`. The Hand uses a dedicated registry database credential and
the node service token for private management. Discovery remains in Valkey;
audit delivery is asynchronous and best effort. No registry operation reads
Control Panel API, and audit delivery failure does not block MCP.
The Hand has no repository credential, workspace mount or skill execution
facility. All current access requires existing node authorization; a skill's
public flag is publication intent, not an anonymous access grant.

## Operator lifecycle

The Hand exposes a service-token-protected administrative contract at
`/private/skills/sources`. Gateway never publishes this route. Control Panel
preserves the existing authenticated `/admin/api/skills/sources` proxy
(browser path `/api/skills/sources`) and admits the operator before forwarding.
The private reader endpoints are under `/private/skills/readers/sources`;
MCP tools use the in-process registry directly.
Create a GitHub source with a stable ID, owner/repository, and optional
repository-relative marketplace root, or an explicitly local library with no
repository or commit. For the selected source:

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

Registry data lives in the Hand's dedicated PostgreSQL/SQLx database
(or explicitly selected SQLite for local tests). The schema marker
`skills_manager_schema = 0001_registry` identifies the independent registry.
The stored source and immutable revision representation remains identical
to legacy Control Panel migration 0006. Source updates do not overwrite
approved snapshots.
Limits: 32 sources, four revisions per source, 128 packages, 512 skills,
8192 archive entries, 16 MiB compressed archive, 64 MiB uncompressed archive,
2 MiB per file and 16 MiB selected content. Use explicit removal to free
history. No scheduled refresh or auto-approval. Each save consumes a retained revision;
remove an inactive revision explicitly when the four-revision limit is reached.

## Existing registry cutover

The existing PostgreSQL dependency can host a separate logical database
`briareus_skills` with its own login of the same name. Provision it through
the database operator, with no superuser, role creation, database creation,
replication or bypass-RLS authority. Give the login access to its database
only; do not grant rights to the Control Panel tables. Keep the password in
the protected runtime `SKILLS_POSTGRES_PASSWORD` variable; use
`SKILLS_POSTGRES_HOST`, `SKILLS_POSTGRES_PORT`,
`SKILLS_POSTGRES_DATABASE` and `SKILLS_POSTGRES_USERNAME` for the
non-secret connection settings. Do not mount the panel database or pass its
credentials to the running Hand.

Normal startup requires a valid independent registry marker. It never
automatically creates an empty production registry, reads the legacy
registry or retries a failed migration. For a genuinely fresh installation,
run the owner executable once with `--init-empty` and the target connection
settings. For an existing installation use `--migrate-legacy` **instead**:

1. Inventory the actual installed Hands and the old registry on each
   affected node. Confirm a recoverable PostgreSQL backup and existing
   credential custody. Obtain coordinated cutover authorization before any
   deployment hold or temporary write unavailability.
2. Provision the empty destination database and dedicated role. Prepare the
   reviewed new binary/image and protected target variables before replacing
   the working Hand or publishing a change that would trigger its deployment.
3. Quiesce legacy registry writers for the entire transfer and cutover.
   The source must not receive edits between copying and switching the
   panel proxy. Preserve read availability where possible, and verify any
   database write lock remains held until the new owner is ready.
4. Execute the new Hand binary once with `--migrate-legacy` using its
   target settings and separately scoped, temporary read-only
   `SKILLS_LEGACY_POSTGRES_HOST`, `SKILLS_LEGACY_POSTGRES_PORT`,
   `SKILLS_LEGACY_POSTGRES_DATABASE`, `SKILLS_LEGACY_POSTGRES_USERNAME`,
   `SKILLS_LEGACY_POSTGRES_PASSWORD`. Do not persist these legacy
   variables in the Hand deployment. The source transaction is read-only
   and repeatable-read. The empty destination is initialized and copied
   in one transaction; each source, generation, active revision, retained
   draft, snapshot digest and file hash is checked. An empty source,
   unexpected/orphan rows, malformed data or nonempty destination fails
   closed; no destination marker is committed. Old rows are never deleted.
5. Verify the transferred inventory and exact active revision identifiers,
   settings and retained draft bytes against the frozen source. Start the
   new Hand with only its own database credentials; switch the Control Panel
   proxy to the already-ready Hand. Release the legacy writer hold only after
   both new services are accepted. Prevent further legacy writes.
6. Verify authenticated MCP discovery, reads, policies, and panel
   administration. Test the new Hand with Control Panel unavailable on an
   isolated integration fixture before any live failure test. Restore any
   temporary deployment holds and reconcile both nodes with validated source.
   Keep the old registry and backup until recovery/retirement is approved.

A rollback after any new registry write requires a reviewed reverse data
transfer or restore; merely restoring the old image would expose stale
instructions. Never initialize over a partially populated registry.

The local/test backend is explicitly `SKILLS_DATABASE_BACKEND=sqlite` and
`SKILLS_SQLITE_PATH`; one-time transfer supports like-to-like PostgreSQL or
SQLite. A developer Compose installation must provision and initialize the
separate database before starting this optional Hand.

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

## Deployment and acceptance

Compose is owner-local; generate/check the Coolify entrypoint through the
native renderer. Watch only `services/hands/skills-manager/**`. The catalog,
Control Panel API and shared contract changes also need their affected owners
validated before integration and deployment.

Acceptance: source import of pinned AI Agent Workflow archive; independent
review/activation; authorized admin and agent reads; disabled/revision and
path/integrity negative tests; persisted restart; actual PostgreSQL transfer
with retained draft and policy; all six MCP tools without Control Panel;
local MCP schema and calls; then an ordinary ChatGPT chat using the published
node endpoint. Do not equate unit tests or container health with the final
consumer check.
