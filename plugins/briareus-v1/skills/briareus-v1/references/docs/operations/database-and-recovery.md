# Database, lifecycle and recovery — V1

## PostgreSQL versus SQLite

Control Panel API retains historical account/configuration/audit data and administrative snapshots; authoritative provider accounts/policies live with their Hands, and public MCP invocation audit lives with Gateway. The API default production backend is **PostgreSQL** with SQLx and the native schema baseline. An explicit `CONTROL_PANEL_DATABASE_BACKEND=sqlite` with `CONTROL_PANEL_SQLITE_PATH` provides a supported lightweight **local/test** database through the same repository and migration layer. No implicit fallback occurs when PostgreSQL fails.

Skills Manager owns the `skills_manager` schema in the existing PostgreSQL
database, using the common node credential. Its legacy Control Panel tables
remain a read-only recovery source after the atomic transfer; do not drop
them or reopen legacy writes during the cutover. Follow the [Hand-owned migration procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover).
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

## Historical Panel audit archival and final retirement (#594)

Gateway persists current public MCP invocation outcomes in its own bounded,
append-only, volume-backed journal, readable by the Panel through the protected
Gateway API. The older Panel database still contains the historical
`public.invocations` table and management/configuration tables. It is not
the runtime audit authority, but it is still used by Panel API startup and
historical readers; **do not drop or neutralize it while these consumers exist**.

Tambov evidence on 2026-12-09: 10,000 retained legacy invocation rows were
exported without mutation to a protected per-table PostgreSQL custom archive
under `/root/briareus-owner-accounts-594-backups/` (mode 0700, archive 0600).
`pg_restore --file=/dev/null` successfully decoded the archive, its SHA-256
checksum verified and the legacy row count remained 10,000 before and after.
A second check restored that single-table archive into a disposable PostgreSQL 16\ncontainer with networking disabled, tmpfs-only data and synthetic credentials.\nAll 10,000 rows were present after restore; the fixture was removed. This\nverifies the archived table, **not** full Panel API recovery, a complete\nnode database restore or any Morshansk archive.
The old history ends at 2026-12-07 14:38:47 UTC; Gateway journal begins at
2026-12-07 13:31:35 UTC, so their time ranges overlap for roughly 67 minutes.
Different event schemas and invocation identifiers mean timestamps alone are
not a safe deduplication key.

For final cutover, first preserve an immutable, verified archive of all
legacy account/policy/management and invocation records and the protected
credential recovery material for **each** node. Confirm the Gateway journal
is durable and complete over the intended interval, reconcile overlaps by
actual request identity/protocol semantics and document unmatched or unknown
outcomes. Verify a restore into a **disposable** PostgreSQL fixture and
recovery of administration after Panel absence. Only after every Panel
reader/startup migration has removed its dependency and the owner has
accepted the retention and deletion policy may a reviewed, reversible
forward migration retire any legacy table. The currently retained archives
and original database must remain untouched until that approval; never
issue an unreviewed `DROP TABLE`, `TRUNCATE` or blanket secret removal.

## Schema updates and rollback

The API validates and applies native schema migrations before serving. Schema changes must be reviewed and tested on fresh and existing data before deployment. An incompatible unversioned schema or failed revision must fail closed, not silently reset persistent tables. Never stamp an arbitrary database version merely to start a container.

Back up the production PostgreSQL database and preserve the configured encryption key/other protected secrets before an incompatible schema change. Reverting the application image does not reverse a migration; plan a reviewed forward fix or an explicit data restore. Existing physical volume names remain stable during node or Coolify resource renames.

## Runtime state

Server jobs and their logs have a separate retention policy from workspace files. A job-log cleanup must **never** remove source workspaces or another agent's active process. The Browser profile is distinct from downloads and can contain authenticated state. Native Ghidra project storage remains separately owned. Shared Valkey caches/discovery leases are not the authoritative durable account store.

See [Server](../hands/server.md), [Dependencies](../services/dependencies.md), [deployment](deployment.md).
