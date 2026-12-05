# Native Control Panel schema

One logical migration: `0001_initial`. PostgreSQL and explicitly selected
SQLite have dialect-specific SQL for the same schema; there is no historical
revision executor. The native version table is `control_panel_schema`.

Fresh databases receive the complete schema and the default Grafana policy
in one transaction. Adoption of the deployed predecessor is metadata-only:
require the sole former head `0004_grafana_policy`, compare tables, columns,
defaults, keys and indexes to `schema.json`, then replace the obsolete
version table atomically. Preserve all application rows, IDs, sequences,
settings and encrypted credentials. Reject incomplete, unknown or ambiguous
schemas rather than stamp them as migrated. Keep the existing transaction
advisory lock and SQLite immediate transaction. Do not start the old API
against a database whose version metadata has been converted.

Before cutover, stop previous API writers and validate the actual node's
database against the baseline. Rollback to the old image requires a reviewed
restoration of its original version metadata (or a database restore); an
image rollback alone is insufficient. See
[database and recovery](../../../../docs/operations/database-and-recovery.md).

Tests: `cargo test --locked --manifest-path services/control-panel/api/Cargo.toml`.
Run the native PostgreSQL test with an explicitly provisioned disposable local
PostgreSQL toolchain, `BRIAREUS_TEST_PG_BIN_DIR`, and
`--test native_postgres -- --ignored`. It never accepts a production database
URL. The reference cross-language check was performed on disposable
Python-created head databases; native regressions retain a nonsecret old
Fernet vector. No Python runtime is required by these Rust tests.
