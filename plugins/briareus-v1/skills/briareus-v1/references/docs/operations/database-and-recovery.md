# Database, lifecycle and recovery — V1

## PostgreSQL versus SQLite

Control Panel API owns account/configuration/audit application data. Its default production backend is **PostgreSQL** with SQLx and the native schema baseline. An explicit `CONTROL_PANEL_DATABASE_BACKEND=sqlite` with `CONTROL_PANEL_SQLITE_PATH` provides a supported lightweight **local/test** database through the same repository and migration layer. No implicit fallback occurs when PostgreSQL fails.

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

## Schema updates and rollback

The API validates and applies native schema migrations before serving. Schema changes must be reviewed and tested on fresh and existing data before deployment. An incompatible unversioned schema or failed revision must fail closed, not silently reset persistent tables. Never stamp an arbitrary database version merely to start a container.

Back up the production PostgreSQL database and preserve the configured encryption key/other protected secrets before an incompatible schema change. Reverting the application image does not reverse a migration; plan a reviewed forward fix or an explicit data restore. Existing physical volume names remain stable during node or Coolify resource renames.

## Runtime state

Server jobs and their logs have a separate retention policy from workspace files. A job-log cleanup must **never** remove source workspaces or another agent's active process. The Browser profile is distinct from downloads and can contain authenticated state. Native Ghidra project storage remains separately owned. Shared Valkey caches/discovery leases are not the authoritative durable account store.

See [Server](../hands/server.md), [Dependencies](../services/dependencies.md), [deployment](deployment.md).
