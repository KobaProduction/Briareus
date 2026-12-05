# Native Control Panel schema

The immutable native baseline is `0001_initial`. PostgreSQL and explicitly
selected SQLite use dialect-specific baseline SQL and the same logical
schema in `schema.json`. The current head is `0002_remove_mcp_timeout`,
which drops only the retired `mcp_runtime_settings` table. Fresh databases
apply both revisions within one transaction.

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
the independent MCP relay implementation. Rollback to the previous native
image requires reviewed restoration of the retired table and its version
metadata (or a database restore); an image rollback alone is insufficient.
Do not start a retired Python API against converted metadata. See
[database and recovery](../../../../docs/operations/database-and-recovery.md).

Tests: `cargo test --locked --manifest-path services/control-panel/api/Cargo.toml`.
Run the native PostgreSQL test with an explicitly provisioned disposable local
PostgreSQL toolchain, `BRIAREUS_TEST_PG_BIN_DIR`, and
`--test native_postgres -- --ignored`. It never accepts a production database
URL. The reference cross-language check was performed on disposable
Python-created head databases; native regressions retain a nonsecret old
Fernet vector. No Python runtime is required by these Rust tests.
