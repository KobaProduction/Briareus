# Briareus service validation

Run from the repository root:

```sh
python tests/run_briareus_contracts.py test_briareus_operational_integrity
```

Service-local behavior belongs in this directory. Cross-service authority, telemetry and deployment contracts are owned by `tests/integration/contracts`; test helpers are in `tests/support`. The runner resolves each service and shared module from its independent source root.

## Native Rust checks

```sh
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

The default native tests use deterministic HTTP fixtures and real
Streamable HTTP MCP clients. They do not access saved user projects.

### Real Java acceptance (explicit opt-in)

Build the unchanged external Ghidra MCP against its compatible Ghidra
installation. Start a test worker on loopback with fresh project and
artifact roots outside dot-prefixed path components (Ghidra rejects
those project paths). Create a disposable project whose name starts with
`analyzer_g_acceptance_`, import a small ELF containing an analyzed
`main` function, then close the project. Start the development Rust
Analyzer-G on loopback, selecting only that test worker via
`GHIDRA_MCP_WORKER_URLS`. Disable audit and external telemetry in this
fixture. Never point either process at production project roots.

Run against the local Rust MCP endpoint:

```sh
ANALYZER_G_TEST_MCP_URL=http://127.0.0.1:8000/mcp \
ANALYZER_G_TEST_PROJECT=analyzer_g_acceptance_example \
ANALYZER_G_TEST_PROGRAM=fixture.elf \
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml \
  --test java_acceptance -- --ignored --nocapture
```

This test deliberately changes and saves one annotation in the disposable
project. Stop the test processes and remove the test roots afterward.
The opt-in test is distinct from CI fixture coverage and is not
production acceptance.
