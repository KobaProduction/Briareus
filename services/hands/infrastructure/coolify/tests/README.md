# Coolify native MCP contracts

Run from the owner directory:

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
```

All owner tests are Rust. Cargo starts the native binary and isolated synthetic
HTTP providers, then checks the exact 25-tool MCP catalog, workflow skill,
resources, prompts, all provider routes, permission diagnostics, confirmation
guards and audit redaction. Tests use loopback listeners and a cleared child
environment; no Python, production credentials, Docker or live provider
operations are required. The dedicated Coolify CI workflow runs the same suite.

## Independent owner-account MCP fixture

The full native binary integration tests now start an isolated disposable
PostgreSQL cluster on 127.0.0.1 with a random port and synthetic credentials.
The test runner must supply `BRIAREUS_TEST_PG_BIN_DIR` containing `initdb` and
`pg_ctl`. No production PostgreSQL URL or application key is accepted.
The fixture stages one Coolify Hand account in its schema in shared PostgreSQL,
activates the store, starts the
real Coolify Hand without `CONTROL_PANEL_URL`, verifies MCP operations and
provider failures, then checks that no account calls reached the legacy
Panel mock. Revocation and credential revision are changed in PostgreSQL.
CI provisions the local PostgreSQL toolchain before running `cargo test`.
The fixture is destroyed when the test ends.
