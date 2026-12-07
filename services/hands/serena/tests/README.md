# Serena native contracts

The Rust unit tests cover persisted registry compatibility, atomic registry
updates, catalog filtering and precise expected edit rejection classification.

The Rust integration suite and its isolated stdio fixture are built with
the test-only `contract-fixture` feature. They exercise the real private
HTTP listener, Unix-socket engine supervisor and child process transport, project isolation, persistence,
path and symlink rejection, MCP schemas and result shape, blocked tools,
busy and unlimited process limits, idle reaping, no replay after transport
loss, upstream errors and descendant cleanup. Independent restart tests verify that
Hand replacement does not replace the Engine and Engine replacement refreshes
the catalog without losing the Hand registry.

From the repository root, with the protected operator-owned fixture
workspace provisioned:

```sh
cargo test --locked --features contract-fixture --manifest-path services/hands/serena/Cargo.toml
cargo clippy --locked --all-targets --features contract-fixture --manifest-path services/hands/serena/Cargo.toml -- -D warnings
```

The tests run the same Python supervisor as the Engine, with only the
operator-controlled executable replaced by a Rust stdio fixture. The engine
admission tests run with:

```sh
python3 -m unittest discover -s engines/serena/tests -v
```

Set `SERENA_TEST_WORKSPACE` (defaults to `/workspace`) and, optionally,
`SERENA_TEST_TEMP_ROOT` to an existing writable directory inside it.
The workspace must be root-owned and sticky, with a root-owned read-only
`toolchains/bin` and `toolchains/serena/serena_config.yml`; CI provisions a
separate test workspace. Do not change real toolchain permissions.
Tests create disposable projects and private state, never real provider
credentials or live Serena state. The fixture feature is not enabled
in the production image.

The Hand and Engine images build independently. The Engine image checks the
frozen upstream dependency recipe. Separate real Serena/LSP acceptance requires a pinned upstream
executable, disposable project, isolated state directory and approved
operator configuration; do not reuse the production state volume.

For the real upstream acceptance, install the exact upstream revision and
frozen dependencies specified by the Engine Dockerfile outside the runtime
state volume. Use the existing operator-provisioned Rust Analyzer and
Pyright. Run from the repository root:

```sh
SERENA_REAL_COMMAND=/absolute/path/to/serena \
  cargo test --locked --features contract-fixture \
  --manifest-path services/hands/serena/Cargo.toml --test mcp_contracts \
  real_upstream_symbols_references_and_edit -- --ignored --nocapture
```

This verifies the complete pinned tool inventory (31 scoped tools), Rust
document symbols, cross-crate references, Pyright symbols, successful
editing, a rejected replacement and project shutdown. No trust patterns,
production credentials or production state are modified.
