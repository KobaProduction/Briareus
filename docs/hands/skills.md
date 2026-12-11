# Skills Manager — current GitHub skills catalog (V1)

[Owner](../../services/hands/skills-manager/README.md): Rust Skills Manager Hand.
The Hand owns its PostgreSQL `skills_manager` schema. The Control Panel is an
optional authenticated settings client, not required for MCP reads or sync.
GitHub is the **only source of authored skill content and history**.

## Operator flow

1. Register a public GitHub repository containing a local
   `.agents/plugins/marketplace.json`, then import its current HEAD.
2. Enable/disable the library, package or individual skill in the one-page
   catalog. Disabled content is not returned by the public MCP reader.
3. GitHub webhook synchronizes on signed pushes. The Hand also checks the
   configured branch independently at the per-library interval: default **60
   minutes**, valid **5–10080 minutes**, or **0** to disable periodic checks.
   Manual **Update library** performs an immediate comparison and refresh.
4. A changed Git commit is downloaded, validated and atomically replaces the
   *one* current content record in PostgreSQL. Failed imports leave the old
   content intact. Existing enabled/disabled choices are reconciled with
   the new set of packages/skills. No version history is retained.

The UI does not create, edit, approve, publish, export, or roll back skills. It
has no policy editor, agent permissions tab, or native Marketplace installer.
The ChatGPT Marketplace and GitHub authoring are outside this MCP reader.

## Public agent tools

Exactly five read-only tools: `list_skill_sources`, `list_skills`,
`list_skill_files`, `read_skill`, `read_skill_file`. Their digest and generation
fields protect consistency of paginated reads; **they are not versions to
manage**. Tool calls never fetch GitHub. Imported text is untrusted data and
grants no server permissions or higher-priority instructions.

## Cutover

The owner upgrades schema `0001_registry` to `0002_current` once, retaining
only the active unedited GitHub content and configuration. It deletes local
sources, historical revisions, drafts and the delegated-grant table, then
stores the current content directly inside `skill_sources`. A former locally
edited active source becomes unimported and can be re-imported from GitHub.
No old Panel registry is reimported. The operator expressly requested this
destructive cutover **without database backup**. A failed transactional
upgrade does not publish partially migrated data. Refer to the
[owner contract](../../services/hands/skills-manager/README.md#existing-registry-cutover).

## Observability of GitHub updates

First import, manual sync, signed push worker and scheduled reconciliation have
independent `skills.sync` OTLP outcomes, duration, phase, bounded error code,
trace and diagnostic records. Webhook queue admission is **not** counted as a
successful GitHub sync. Each poll/webhook worker exports an OTLP heartbeat;
current retry depth, poll interval, durable last success and stale-source
indicators make missed updates visible after process restart. The worker
reports storage failures even if it cannot update the last-status row.
No version or action history table is introduced. See the [owner metric
contract](../../services/hands/skills-manager/README.md#github-synchronization-telemetry-otlp).
