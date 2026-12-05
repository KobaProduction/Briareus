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
