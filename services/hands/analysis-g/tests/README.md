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
Streamable HTTP MCP clients. They cover project routing, cancellation and
request replay, invalid staging/download offsets, cleanup on confirmed
failure, quarantine on ambiguous import, and workspace path confinement.
They do not access saved user projects.

### Real Java acceptance (explicit opt-in)

Build the unchanged external Ghidra MCP against its compatible Ghidra
installation. Start a test worker on loopback with fresh project and
artifact roots outside dot-prefixed path components (Ghidra rejects
those project paths). Create a disposable project whose name starts with
`analyzer_g_acceptance_`, import a small ELF containing an analyzed
`main` function, then close the project. Start the development Rust
Analyzer-G on loopback, selecting only that test worker via
`GHIDRA_MCP_WORKER_URLS`. Disable audit, external telemetry and service discovery
(`RUST_MCP_DISCOVERY_ENABLED=false`) in this fixture. Never point either process at production project roots.

Run against the local Rust MCP endpoint:

```sh
ANALYZER_G_TEST_MCP_URL=http://127.0.0.1:8000/mcp \
ANALYZER_G_TEST_PROJECT=analyzer_g_acceptance_example \
ANALYZER_G_TEST_PROGRAM=fixture.elf \
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml \
  --test java_acceptance -- --ignored --nocapture
```

This test deliberately changes and saves one annotation in the disposable
project. To include all five workspace transfer tools, configure the Rust
process with `SERVER_MOUNT_PATH` pointing to a separate disposable directory
named `workspace`, put an ELF named `input.elf` larger than 1 MiB in that
directory, ensure the native file root has an `exports` subdirectory, and
set `ANALYZER_G_TEST_WORKSPACE` to the same workspace path when running the
test. It verifies ELF staging, GZF export/reimport, GAR archive/restore,
no-clobber publication, and the original/restored project routing and
saved annotation. Verify the native `.koba-stage` and `exports`
directories and local partial outputs are empty after a successful run.
Stop the test processes and remove the disposable test roots afterward.
The opt-in test is distinct from CI fixture coverage and is not
production acceptance.


## Managed job checks

The default Rust fixtures cover exclusive journal ownership, persisted
native failure output, UUID deduplication, cancellation quarantine, and
reopening an interrupted running record with supervisor-generation proof.
For the opt-in Java acceptance, set `ANALYZER_G_JOB_ROOT` to an existing
disposable directory or mount the fixture supervisor directory. For the
inline script scenario, explicitly enable both
`ANALYZER_G_ALLOW_SCRIPTS=true` and `GHIDRA_MCP_ALLOW_SCRIPTS=1` on their
respective test processes. The acceptance script only prints a marker.
If a supervisor directory is configured, its worker PID must describe
the test worker. The real acceptance verifies managed behavior and
script results and duplicate UUID submission, not a real forced JVM
restart. Never use a production journal or worker for this test.


## Stored scripts, retention and ordinary request recovery

The native job fixtures verify source scoping and symlink rejection,
SHA-256 binding, UUID deduplication after a source changes, terminal
output discard and refusal to discard unconfirmed work. The opt-in Java
acceptance creates one reviewed test source inside the disposable
workspace and executes it through the managed job API.

The worker-fence fixtures verify persistence across reopening the router,
rejection of a merely changed PID for a pending ordinary request, explicit
supervisor recovery and reconciliation of a previously sent supervisor
command without replay. They simulate the supervisor protocol; they
do not establish production JVM restart behavior. Session tests cover
confirmed save/close on normal shutdown and preservation on a save failure.
