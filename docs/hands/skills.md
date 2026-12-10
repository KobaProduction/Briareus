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

For normal updates of an already approved GitHub library, the operator presses **Update library** in Library. An operator configures encrypted GitHub webhook updates inside **Library → Library settings** for the selected, already-approved GitHub library, without creating another source or entering its repository again: a dedicated HTTPS ingress to the Hand's webhook-only listener (port 8001) accepts signed successful `workflow_run` events for the chosen repository/branch/workflow and enqueues a durable update, without Gateway or Control Panel at runtime. The Hand resolves the configured upstream HEAD and atomically activates a validated replacement if eligible. Signed agents can invoke `update_skill_source` for existing approved sources without a prior grants/registration step; a verified update invocation registers the client if needed and updates are enabled by default per client and can be disabled in Permissions without granting Import/Activate/Edit. A locally edited active revision or incompatible rule/history requires manual review; webhook-driven retries use a bounded persistent queue, not scheduled upstream polling. The Hand refreshes the currently configured upstream HEAD after a signed successful workflow event, including publication workflows that create a follow-up commit. This bounded update changes the active instructions, so an approved repository is an explicit content trust boundary.

The operator stages a pinned repository revision, reviews its contents,
explicitly approves the snapshot digest and enables the source. Ordinary agent reads
are limited to active approved snapshots. Explicitly delegated review and
mutation grants follow the [owner authorization contract](../../services/hands/skills-manager/README.md#delegated-administration-591). Imported content is data, never
server configuration or executable code. Updates do not require rebuilding
the Hand. See the owner contract for scope, limits, and authorization.

The Control Panel management page supports local libraries and pinned
GitHub sources, text-file editing, immutable candidate revisions, activation
and rollback, source/package/skill switches, and mandatory policies. Editing
a Git-imported snapshot retains the original commit and the exact parent
revision; it does not write back to Git. Disabled skills suspend their rules
without deleting them.

Skills Manager is the first Hand in the [Knowledge family](README.md#knowledge-family).
The independent registry owns the `skills_manager` schema in the existing
node PostgreSQL database, using the common connection settings. The Hand serves MCP reads locally and
the panel uses its private management API. The legacy registry is transferred transactionally on first PostgreSQL
startup, with exact source and snapshot preservation, according to
the [owner cutover procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover).
This source contract alone does not certify that a deployed node has migrated.

The Permissions view manages verified MCP client grants; elevated administrative MCP operations are denied by default, except the limited source-update capability enabled by default for registered agents and revocable by the operator.

The Marketplace view adds an explicit upstream check, package browsing and
local ZIP export of enabled, approved skills with exact provenance. See the
[owner export contract](../../services/hands/skills-manager/README.md#marketplace-and-native-export).
Native installation and publication remain separate user actions. Private
repository adapters remain follow-up work. Source contracts do not certify
live availability or authenticated consumer acceptance.
