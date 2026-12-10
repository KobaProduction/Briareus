# Control Panel API validation

Use the native quality gate from the repository root:

```sh
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --native-only services/control-panel/api/Cargo.toml
```

This checks format, Clippy and Rust tests, including actual HTTP/MCP/WebSocket
fixtures, SQLite schema adoption, encrypted credentials, owner policies,
atomic removal of retired invocation/logging and owner-compatibility tables, and active snapshot preservation,
and provider wire contracts. It does not claim PostgreSQL acceptance.

Production defaults to PostgreSQL. SQLite is explicitly selected with
`CONTROL_PANEL_DATABASE_BACKEND=sqlite` and
`CONTROL_PANEL_SQLITE_PATH`, including `:memory:` for a single-process
fixture. There is no implicit fallback. Both engines use the same logical
native baseline and validate existing tables before adoption.

For PostgreSQL, provision disposable local `initdb` and `pg_ctl` binaries
and set `BRIAREUS_TEST_PG_BIN_DIR`. The test creates a private Unix-socket
cluster and explicitly named fixture databases, not production connections.

```sh
cargo test --locked --manifest-path services/control-panel/api/Cargo.toml --test native_postgres -- --ignored
```

The aggregate gate selects `BRIAREUS_TEST_DATABASE_BACKEND=sqlite`,
`postgresql` or `both`. PostgreSQL and both require the real native
PostgreSQL test; a missing toolchain or failed test cannot produce a receipt.
The [native Gateway/API runtime contracts](../../../gateway/tests/native_control_panel_runtime.rs)
exercise the built native API and Gateway with isolated identity fixtures.
See [migration ownership](../migrations/README.md) and
[database/recovery](../../../../docs/operations/database-and-recovery.md).
