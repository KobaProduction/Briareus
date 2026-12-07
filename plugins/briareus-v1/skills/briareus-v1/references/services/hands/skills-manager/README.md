# Skills Manager Hand

Native Rust Skills Manager for issue #563. The Hand owns domain logic,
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
`/private/skills/sources`. Gateway never publishes this route. Control Panel
preserves the existing authenticated `/admin/api/skills/sources` proxy
(browser path `/api/skills/sources`) and admits the operator before forwarding.
The private reader endpoints are under `/private/skills/readers/sources`;
MCP tools use the in-process registry directly.
Create a GitHub source with a stable ID, owner/repository, and optional
repository-relative marketplace root, or an explicitly local library with no
repository or commit. For the selected source:

- GET `/upstream?generation=...`: resolve public GitHub HEAD to an exact
  commit without changing the source or staging a revision.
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

Registry data lives in the Hand-owned `skills_manager` schema of the
existing PostgreSQL database (or explicitly selected SQLite for local tests).
The schema marker `skills_manager.skills_manager_schema = 0001_registry`
identifies the independent registry.
The stored source and immutable revision representation remains identical
to legacy Control Panel migration 0006. Source updates do not overwrite
approved snapshots.
Limits: 32 sources, four revisions per source, 128 packages, 512 skills,
8192 archive entries, 16 MiB compressed archive, 64 MiB uncompressed archive,
2 MiB per file and 16 MiB selected content. Use explicit removal to free
history. No scheduled refresh or auto-approval. Each save consumes a retained revision;
remove an inactive revision explicitly when the four-revision limit is reached.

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
   backup until explicit retirement.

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

## Marketplace and native export

The panel Marketplace view lists packages in the selected source and supports
an explicit upstream check. Import still stages an exact commit; approval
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

Native installation remains a separate user action. In a ChatGPT client with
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
with retained draft and policy; all six MCP tools without Control Panel;
local MCP schema and calls; then an ordinary ChatGPT chat using the published
node endpoint. Do not equate unit tests or container health with the final
consumer check.
