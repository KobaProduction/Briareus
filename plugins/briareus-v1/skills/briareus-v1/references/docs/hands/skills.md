# Skills Manager (V1)

Owner: [Rust Skills Manager Hand](../../services/hands/skills-manager/README.md).
The Hand owns persistent registry and domain administration. Control Panel
API is its authenticated management client. The canonical service ID is
`skills-manager`, group `knowledge`.

Agent Skills are portable directories with `SKILL.md` frontmatter and
supporting files. Native client installation, GitHub plugin marketplace
synchronization, MCP resources, and callable MCP tools are distinct surfaces.
This Hand deliberately exposes callable tools so a client need not support
native Skill installation or a special Skills protocol. The independent
AI Agent Workflow library remains the source owner.

For webhook setup, the **Automatically update library** switch in
Library settings defaults to on for a new configuration; previously saved
choices are retained. The Hand stores the preference separately from
effective readiness (saved secret, enabled source, approved unedited revision).
A signed `ping` is accepted after saving a matching secret even if automatic
updates are switched off. Known sources without a secret return HTTP 409
with JSON `webhook_secret_not_configured`, not a misleading HTTP 404.
A signed push with updates disabled returns HTTP 409 with an explicit
`webhook_auto_update_disabled` or `webhook_source_not_ready` error.
Unknown source identifiers continue to return HTTP 404. Changing readiness
does not discard the operator's enabled preference.

For normal updates of an already approved GitHub library, the operator presses **Update library** in Library. An operator configures encrypted GitHub webhook updates inside **Library → Library settings** for the selected GitHub source without entering its repository again: the existing public HTTPS origin from MCP Connections has a dedicated route to the Hand's webhook-only listener (port 8001), accepting signed GitHub `push` events for the selected repository and branch and enqueues a durable update, without Gateway or Control Panel at runtime. The Hand resolves the configured upstream HEAD and atomically activates a validated replacement if eligible. Verified agents can register with `get_skill_permissions` without a prior grant, but `update_skill_source` requires the operator to enable the client-specific update permission in Permissions. A source update remains distinct from Import/Activate/Edit grants. Existing saved client choices are preserved. A locally edited active revision or incompatible policy requires manual review; webhook-driven retries use a bounded persistent queue, not scheduled upstream polling. GitHub updates refresh the configured branch and keep the latest active imported snapshot; superseded approved imports are retired atomically and pending drafts are preserved. This bounded update changes the active instructions, so an approved repository is an explicit content trust boundary.

The operator stages a pinned repository revision, reviews its contents,
explicitly approves the snapshot digest and enables the source. Ordinary agent reads
are limited to active approved snapshots. Explicitly delegated review and
mutation grants follow the [owner authorization contract](../../services/hands/skills-manager/README.md#delegated-administration-591). Imported content is data, never
server configuration or executable code. Updates do not require rebuilding
the Hand. See the owner contract for scope, limits, and authorization.

The Control Panel management page supports local libraries and GitHub sources,
library/package/skill switches, explicit updating and mandatory policies.
GitHub libraries have no user-facing revision history or local edit controls:
change the upstream GitHub repository through GitHub with authorized credentials,
then let Skill Manager synchronize it. Local libraries retain their draft and
approval workflow. The backend still uses internal content digests and generation
checks for atomic reads/writes; they are not a GitHub version manager. Disabled
skills suspend their rules
without deleting them.

Skills Manager is the first Hand in the [Knowledge family](README.md#knowledge-family).
The independent registry owns the `skills_manager` schema in the existing
node PostgreSQL database, using the common connection settings. The Hand serves MCP reads locally and
the panel uses its private management API. The legacy registry is transferred transactionally on first PostgreSQL
startup, with exact source and snapshot preservation, according to
the [owner cutover procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover).
This source contract alone does not certify that a deployed node has migrated.

The Permissions view manages verified OAuth client connections, not individual agents or chats. New client registrations are read-only: even the limited source-update capability requires explicit operator approval. Existing saved permissions remain unchanged.

The Marketplace view adds an explicit upstream check, package browsing and
local ZIP export of enabled, approved skills with exact provenance. See the
[owner export contract](../../services/hands/skills-manager/README.md#marketplace-and-native-export).
The standard ChatGPT GitHub Marketplace import and sync are separate from this MCP registry: ChatGPT workspace administrators can import supported GitHub marketplaces and sync them in the client. Native installation and MCP library authorization remain separate actions. Private
repository adapters remain follow-up work. Source contracts do not certify
live availability or authenticated consumer acceptance.
