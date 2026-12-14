# Native Control Panel schema

The immutable native baseline is `0001_initial`. PostgreSQL and explicitly
selected SQLite use dialect-specific baseline SQL and the same logical
schema in `schema.json`. The current head is `0009_retire_panel_compat`.

Implementation ownership is split by responsibility: `src/migrations.rs` only
orchestrates; `plan.rs` classifies database origin and resolves an exact revision;
`schema.rs` builds shared logical schema states; `postgres.rs` owns PostgreSQL
locking, catalog validation and owner-cutover checks; `sqlite.rs` owns the
explicit SQLite transaction and dialect-specific validation. Both backends
apply the same revision plan and preserve fail-closed validation before DDL.

Revision
`0002_remove_mcp_timeout` drops only the retired `mcp_runtime_settings` table.
Revision 0003 changes the retired invocation module ID `analysis` to
`analysis-r` without modifying IDs, timestamps, payloads or other modules.
Fresh databases apply all revisions within one transaction; the prior native
head upgrades directly after exact schema validation. Previously recorded audit rows from the former Hand identity were
canonicalized at the historical 0003 migration. No new Panel audit writes or
retention occur; those tables remain unchanged for strict schema compatibility
until the explicit, transactional revision 0008 cutover.
Revision 0004 adds nullable `commit_name` and `commit_email` columns to each
provider's runtime settings. Existing rows retain all flags and default to
account-derived identity (both columns NULL). The preceding native schema
is validated before the additive transition, and the resulting schema is
validated before the transaction commits. A rollback to a prior binary
requires reviewed schema/data restoration; do not merely change the marker.
Revision 0005 adds nullable commit name/email columns to GitHub and GitLab
account tables and copies a previously configured provider-wide pair to existing
accounts once. It preserves credentials, account IDs, timestamps and other
settings. Newly created accounts default to automatic; legacy provider columns
remain available for compatibility during the rollout. Both the exact 0004
schema and revision 0005 are validated inside the migration transaction.

Revision 0006 adds the Skills Manager source/revision tables and index,
validates the exact 0005 schema first and preserves account commit identities.
The additive schema extension lives in `skills-schema.json`.

Revision 0007 validates the exact 0006 schema and adds the singleton
SigNoz runtime-policy table with an empty grant set and revision 1.
The schema extension lives in `signoz-policy-schema.json`. Existing
accounts, skills and credentials are preserved by revision 0007.

Revision 0008 validates the exact previous 0007 schema, then **atomically drops
only `invocations` and `management_config`** and advances the version marker
under the same PostgreSQL advisory lock or SQLite immediate transaction.
Gateway owns all current MCP audit data; both retired Panel tables have no
remaining runtime readers, writers, routes, retention workers or policy UI.
On fresh installation, the historical immutable 0001 DDL is applied as part
of the upgrade chain but the final 0008 schema has neither retired table.
Unknown layouts, missing indexes or mismatched prior revisions fail closed
before any deletion. Application rollback cannot recover deliberately deleted
historic rows. Verify each configured node's authoritative owner stores,
policies, Skills registry and native PostgreSQL cutover before publishing to
the shared `v1` auto-deploy branch.

Revision 0009 validates exact 0008 and atomically removes **five historic
provider account tables**, **six old Panel runtime-policy tables**, and
**two legacy Skills Manager registry tables**, preserving `cached_snapshots`
and `control_panel_schema`. PostgreSQL first checks that populated legacy
account tables have an active owner schema containing every former account ID,
and that a populated legacy Skills registry has a corresponding owner registry
containing every source ID. A missing owner or unmatched ID aborts the same
transaction before destructive DDL. This one-time cutover check does not
replace independent policy and credential-read acceptance. Private `/internal/accounts*` and
`/internal/runtime-settings/*` legacy routes no longer serve old copies.
Provider credentials and current policies remain in Hand-owned schemas;
Skills Manager has its independent `skills_manager` schema. The immutable
0001 migration and disposable compatibility tests retain original DDL only
for upgrade verification. A fresh database finishes at 0009 without legacy
tables. Older API binaries cannot serve the upgraded schema; restore or
forward-fix explicitly, never downgrade just the version marker.

Existing native databases must match the exact baseline before that forward
transition. Adoption of the deployed Python predecessor requires its sole
former head `0004_grafana_policy` and exact baseline tables, columns,
defaults, keys and indexes. Adoption replaces the old version marker and
applies the same forward transition atomically. All other application rows,
IDs, sequences, settings and encrypted credentials are preserved. Unknown,
ambiguous or incompatible schemas fail closed. Keep the transaction advisory
lock and SQLite immediate transaction.

Before cutover, preserve the database and configured encryption key. Stop
previous API writers before changing the schema. Gateway must already be on
the independent MCP relay implementation. Rollback from revision 0003 requires a reviewed database/version restoration;
an image rollback alone is insufficient. Rollback across revision 0002 also
requires restoration of the retired table. Only the explicitly authorized revision 0008 removes old Panel invocation
rows; previous identity migrations still preserve them.
Do not start a retired Python API against converted metadata. See
[database and recovery](../../../../docs/operations/database-and-recovery.md).

Tests: `cargo test --locked --manifest-path services/control-panel/api/Cargo.toml`.
Run the native PostgreSQL test with an explicitly provisioned disposable local
PostgreSQL toolchain, `BRIAREUS_TEST_PG_BIN_DIR`, and
`--test native_postgres -- --ignored`. It never accepts a production database
URL. The reference cross-language check was performed on disposable
Python-created head databases; native regressions retain a nonsecret old
Fernet vector. No Python runtime is required by these Rust tests.
