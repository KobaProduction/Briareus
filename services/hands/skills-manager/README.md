# Skills Manager Hand

Initial native Rust implementation for issue #563. Source presence does not
mean this service is deployed or connected in ChatGPT.

## Ownership and access

Gateway owns public OIDC authorization. Public resource path is
`/development/skills-manager/mcp`; the Hand listens privately at
`http://skills-manager-mcp-hand:8000/mcp`. It uses the node service token for
read-only Control Panel API requests, existing discovery and audit. It has no
database credential, repository credential, workspace mount or skill execution
facility. Control Panel API is the only registry persistence and mutation
owner. All current access requires existing node authorization; a skill's
public flag is publication intent, not an anonymous access grant.

## Operator lifecycle

The existing authenticated administrative API exposes source records and
configuration at `/admin/api/skills/sources` (internal API router path).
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
The Control Panel Development / Skills Manager page uses these routes through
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

Registry data lives in Control Panel PostgreSQL/SQLx (or selected SQLite for
local tests); migration `0005_skills_registry` adds source and immutable
revision tables. Source updates do not overwrite approved snapshots.
Limits: 32 sources, four revisions per source, 128 packages, 512 skills,
8192 archive entries, 16 MiB compressed archive, 64 MiB uncompressed archive,
2 MiB per file and 16 MiB selected content. Use explicit removal to free
history. No scheduled refresh or auto-approval. Each save consumes a retained revision;
remove an inactive revision explicitly when the four-revision limit is reached.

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
path/integrity negative tests; persisted restart; actual PostgreSQL migration;
local MCP schema and calls; then an ordinary ChatGPT chat using the published
node endpoint. Do not equate unit tests or container health with the final
consumer check.
