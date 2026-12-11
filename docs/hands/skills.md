# Skills Manager (V1)

Owner: [Rust Skills Manager Hand](../../services/hands/skills-manager/README.md).
The Hand owns the GitHub skill registry and the `skills_manager` schema in
PostgreSQL. Control Panel is an optional browser administration client.
The independent AI Agent Workflow GitHub repository remains the authoring source.

## Operator workflow

1. Connect a public GitHub repository with a valid local
   `.agents/plugins/marketplace.json` manifest. The Control Panel registers
   the source and imports its current HEAD as one validated, approved and
   enabled snapshot. Source creation and import are two recoverable requests;
   snapshot activation and source enablement are one atomic owner transaction.
2. Browse packages and skills in the selected source. Enable or disable the
   source, individual packages, or individual skills. Disabled items are not
   served to agents. Existing local sources remain readable but cannot be
   authored or imported through this interface.
3. Edit skills in the source GitHub repository. GitHub's signed push webhook
   updates the approved active library automatically when configured. The
   operator can also click **Update library**. The update is validated and
   applied atomically; the repository and branch remain operator-controlled.
4. The Hand also checks GitHub periodically even without a webhook. The
   operator selects the interval per library in the same settings screen:
   default **60 minutes**, allowed **5–10080 minutes**, or **0** to disable
   scheduled checks. A failed check is retried in five minutes. This is
   Hand-owned, persistent reconciliation, not per-browser polling.
5. Configure the GitHub webhook from **GitHub automatic updates** in the
   selected library. The signing secret stays encrypted and write-only, and
   GitHub `ping` can check the signature independently of whether updates are
   enabled. This does not require the Control Panel at runtime.

There is no Skills Manager file editor, manual versions UI, policy editor,
per-agent permissions interface, ZIP export, or separate native Marketplace
installer. Native ChatGPT plugins and Skills installation are a separate
consumer capability, not a feature of this MCP registry.

## Agent access

Public MCP exposes only five read tools: `list_skill_sources`,
`list_skills`, `list_skill_files`, `read_skill` and `read_skill_file`. All imported content is untrusted data; reading a skill
never grants execution or administrative privileges. Older metadata is
read only for safe migration; no agent tool applies legacy policies.

Old MCP mutation, review, policy, import, approval, export and permission-grant tool
names are not published and fail closed if a client tries a cached name.
The owner-private API admits only operator source registration/import,
visibility switches, GitHub sync, active content reads, webhook settings
and configurable independent periodic checks.
The Hand remains independent of Control Panel UI/API and maintains exact
revision digests and generation checks internally for consistency and audit.
A successful GitHub sync replaces the stored active snapshot and clears
superseded imported versions and legacy drafts within one owner transaction.
Take a recoverable database backup before the production cutover.

See the [registry migration procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover)
and the [MCP tool catalog contract](tool-catalog.md) for runtime boundaries.
