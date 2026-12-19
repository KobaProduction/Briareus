# Control Panel API schema and migrations

The API uses one logical schema with PostgreSQL as the production backend.
SQLite is available only when explicitly selected for local/test use; it is
not a production fallback. The canonical logical schema is defined by
`schema.json` and the owner migration source. Do not duplicate the full
revision history in this document.

## Ownership

- Control Panel API owns its administrative snapshots, schema metadata and
  the empty-workspace admission table added in `0010_workspace_admission`.
  This table is keyed by the verified node and is separate from all Hand state.
- Gateway owns public MCP invocation audit.
- Provider Hands own their provider accounts, encrypted credentials and
  runtime policies in separate schemas in the node's shared PostgreSQL database.
- Skills Manager owns its current registry in `skills_manager`.
- The Panel administers owner state through authenticated private APIs; it does
  not read or write another Hand's tables directly.

## Migration invariants

- Each migration validates the exact expected starting schema before DDL and
  validates the resulting schema before committing.
- PostgreSQL migrations use the owner lock and transaction. Explicit SQLite
  migrations use their own transaction and dialect-specific validation.
- Unknown, partial or incompatible schemas fail closed. Never silently reset,
  recreate or downgrade persistent application data or change only a version
  marker to bypass validation.
- Application rollback does not reverse a committed database migration.
  Recovery across an incompatible schema requires a reviewed data/schema
  recovery or a forward fix; do not assume an older image can use a newer schema.
- Apply required migrations to every installed node affected by the change,
  including Tambov/Koba Server and Morshansk where applicable. A node that is
  not affected does not need a routine migration run.
- Create a recovery point only when the actual data-change risk warrants it;
  routine compatible schema/application updates do not require backup-on-backup
  procedures or intermediate migration stages.

## Validation

Run API tests with the selected backend and the native PostgreSQL integration
fixture when the PostgreSQL contract changes:

    cargo test --locked --manifest-path services/control-panel/api/Cargo.toml
    cargo test --locked --manifest-path services/control-panel/api/Cargo.toml --test native_postgres -- --ignored

The PostgreSQL fixture uses a disposable local cluster and never accepts a
production database URL. Tests must verify schema ownership, exact revision
validation, transactional failure behavior and the relevant authenticated
private owner contracts. They do not prove live Coolify variables, production
node state or upstream provider permissions.
