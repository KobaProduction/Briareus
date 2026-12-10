# Database, lifecycle and recovery — V1

## PostgreSQL versus SQLite

Control Panel API retains active administrative snapshots and schema metadata. Revision 0008 removes old invocation/logging tables and revision 0009 retires historical account/policy/Skills copies after exact prior-schema validation. The owner-local credentials and policies, independent Skills Manager registry and Gateway journal are unaffected. Authoritative provider accounts/policies live with their Hands, and public MCP invocation audit lives with Gateway. The API default production backend is **PostgreSQL** with SQLx and the native schema baseline. An explicit `CONTROL_PANEL_DATABASE_BACKEND=sqlite` with `CONTROL_PANEL_SQLITE_PATH` provides a supported lightweight **local/test** database through the same repository and migration layer. No implicit fallback occurs when PostgreSQL fails.

Skills Manager owns the `skills_manager` schema in the existing PostgreSQL
database, using the common node credential. Previously migrated Panel
`public.skill_sources` and `public.skill_revisions` were write-fenced until
the audited 0009 retirement, which removes these old tables and their triggers
without changing owner-managed revisions. Follow the [Hand-owned migration procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover).
The existing PostgreSQL backing service is reused; no additional database
container is introduced.

SQLite contract tests do not prove PostgreSQL advisory locking, concurrency or migration acceptance. Consult [API test backends](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md) and [validation](testing.md) for exact test modes.

## Owner-local terminal and browser policy cutover (#594)

Before deploying the new Server and Playwright binaries, back up the existing
node PostgreSQL data and verify the snapshot. With the old Panel writer still
running, apply the **two explicit source-owned SQL migrations** against the
existing `briareus` database on each participating node:

- `services/hands/server/migrations/0001_owner_terminal_policy.sql` — copies
  `public.runtime_settings` terminal limits into `server_hand.terminal_policy`.
- `services/hands/web/playwright/migrations/0002_external_owner_policy.sql`
  — copies the unnamed external browser policy from `public.browser_runtime_settings`
  into the existing revisioned `playwright_hand.configuration`, preserving
  the independent managed-session upstream URL, rights, sessions and prompts.

Both scripts verify the source/owner records in a transaction, can be rerun
without duplicating state, and retain legacy data. After verifying the owner
policy values and database connectivity, provide Server's existing node
`POSTGRES_PASSWORD` as a runtime Resource ENV from the environment-scoped
value (via the approved Coolify ENV utility; do not generate or rotate it).
The Tambov resource was provisioned by copying the existing value into
Server's application ENV; that is a value copy, not a Shared reference.
Deploy the owner-backed Hands and administrative Panel client only after
all target-node prerequisites are satisfied.
Do not publish to the two-node `v1` Auto Deploy until prerequisites on *both*
nodes are confirmed. During cutover, ensure the old Panel settings writer has
not changed the source rows since migration. Cold-start and authenticated
runtime acceptance must be performed without both Panel applications; keeping
a warm Valkey cache or restarting only one Hand is insufficient proof.

## Retiring Panel compatibility state (#594)

Gateway owns the durable public MCP invocation journal; the Panel reads it
through its authenticated management contract. The old Panel `public.invocations` table is a former audit source, not a
second ongoing writer. All Panel readers, writers, archive UI, retention
workers, audit settings and its legacy realtime topic have been retired.
Version `0008_retire_panel_audit` verifies the strict `0007` schema and
**atomically drops both `invocations` and `management_config`** with the
existing database migration lock. A malformed schema fails closed and leaves
both old tables intact; a healthy database upgrades once and no longer
recreates them on fresh start or restart.

Tambov acceptance on 2026-12-09 verified that the 10,000 former Panel
invocations remained intact, exported them to a short-lived PostgreSQL
fixture, and recovered all 10,000 rows in an isolated PostgreSQL 16 container
without network access. The temporary archive, checksum and Gateway journal
snapshot were **deleted after verification**; no permanent copy is required
for this migration. The old Panel/Gateway journal windows overlap for about
67 minutes, but their different identifiers do not establish which events
are duplicates. Do not blindly merge historic rows into Gateway.

**Operator retention decision (2026-12-09):** after the owner-managed
account, policy and current audit paths have passed the two-node runtime
cutover, complete the administrative reader migration, apply a validated
forward schema cleanup and remove obsolete legacy tables, old credential
copies and the temporary migration backups. Do not create unattended archives
or leave inert recovery files behind. Temporary rollback material is allowed
only while an irreversible migration or restore verification is actually
in progress; remove it in the same after-deploy cleanup after confirming
the authoritative data and access remain healthy. Never erase the only
active copy of an account, current permissions or Gateway's audit journal.


The original schema definitions remain only in immutable source migrations,
which validate older databases before forward-only upgrades. Version
`0009_retire_panel_compat` transactionally removes five old provider-account
copies, six obsolete policy rows/tables and two Skills-registry tables.
The Panel retains `cached_snapshots` and `control_panel_schema`; authoritative
owners retain their own schemas, credentials, policy and current audit.
This revision follows the ordinary shared `v1` release and auto-deployment
on every configured node. Before publication, verify authoritative owner-local
account, policy and Skills state on all participating nodes. The PostgreSQL
cutover also fails closed if any retained account ID or Skills source is not
present in its active owner registry. Physical deletion is verified by
PostgreSQL schema readback, not source tests or deploy status alone.
Do not retain unneeded legacy archives after the accepted cutover.

## Schema updates and rollback

The API validates and applies native schema migrations before serving. Schema changes must be reviewed and tested on fresh and existing data before deployment. An incompatible unversioned schema or failed revision must fail closed, not silently reset persistent tables. Never stamp an arbitrary database version merely to start a container.

Back up the production PostgreSQL database and preserve the configured encryption key/other protected secrets before an incompatible schema change. Reverting the application image does not reverse a migration; plan a reviewed forward fix or an explicit data restore. Existing physical volume names remain stable during node or Coolify resource renames.

## Runtime state

Server jobs and their logs have a separate retention policy from workspace files. A job-log cleanup must **never** remove source workspaces or another agent's active process. The Browser profile is distinct from downloads and can contain authenticated state. Native Ghidra project storage remains separately owned. Shared Valkey caches/discovery leases are not the authoritative durable account store.

See [Server](../hands/server.md), [Dependencies](../services/dependencies.md), [deployment](deployment.md).
