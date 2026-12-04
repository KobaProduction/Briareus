# Coolify native MCP contracts

Run from the owner directory:

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
```

From the repository root, use the frozen development environment to run
`uv run --frozen --no-env-file --group quality python services/hands/infrastructure/coolify/tests/check_mcp_contracts.py -v`.
The harness starts the native binary and isolated synthetic HTTP providers,
and checks the original MCP catalog, workflow skill, all routes, permission
diagnostics, confirmation guards, and audit redaction. Python is test-only.
No production credentials, deployment or provider operations are involved.
