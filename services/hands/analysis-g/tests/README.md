# Briareus service validation

Run from the repository root:

```sh
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

Service-local behavior belongs in this directory. Cross-service authority, telemetry and deployment contracts are owned by `tests/integration/contracts`; test helpers are in `tests/support`. The runner resolves each service and shared module from its independent source root.

## Native Rust checks

```sh
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

Ghidra owner tests use deterministic HTTP fixtures and real
Streamable HTTP MCP clients. Run those with
`cargo test --locked --manifest-path services/hands/ghidra/Cargo.toml`. They cover project routing, cancellation and
request replay, invalid staging/download offsets, cleanup on confirmed
failure, quarantine on ambiguous import, and workspace path confinement.
They do not access saved user projects.

### Real Java acceptance (explicit opt-in)

Build the unchanged external Ghidra MCP against its compatible Ghidra
installation. Start a test worker on loopback with fresh project and
artifact roots outside dot-prefixed path components (Ghidra rejects
those project paths). Create a disposable project whose name starts with
`analyzer_g_acceptance_`, import a small ELF containing an analyzed
`main` function, then close the project. Start the Rust Ghidra Hand on loopback, selecting only that test worker via
`GHIDRA_MCP_WORKER_URLS`. Start Analyzer-G on a different loopback port
with `GHIDRA_MCP_URL` pointing to the Ghidra Hand `/mcp`. Disable audit, external telemetry and service discovery
(`RUST_MCP_DISCOVERY_ENABLED=false`) in this fixture. Never point either process at production project roots.

Run against the local Rust MCP endpoint:

```sh
ANALYZER_G_TEST_MCP_URL=http://127.0.0.1:8000/mcp \
GHIDRA_TEST_MCP_URL=http://127.0.0.1:8001/mcp \
ANALYZER_G_TEST_PROJECT=analyzer_g_acceptance_example \
ANALYZER_G_TEST_PROGRAM=fixture.elf \
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml \
  --test java_acceptance -- --ignored --nocapture
```

This test deliberately changes and saves one annotation in the disposable
project. To include all five workspace transfer tools, configure the Ghidra Hand
with `SERVER_MOUNT_PATH` pointing to a separate disposable directory
named `workspace`, put an ELF named `input.elf` larger than 1 MiB in that
directory, ensure the native file root has an `exports` subdirectory, and
set `ANALYZER_G_TEST_WORKSPACE` to the same workspace path when running the
test. To seed a new isolated fixture via both Hands instead of precreating
it, set `ANALYZER_G_TEST_CREATE_FIXTURE=1` and place the selected ELF
in the disposable workspace under its exact program name. It verifies ELF staging, GZF export/reimport, GAR archive/restore,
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
For the opt-in Java acceptance, set `GHIDRA_MCP_JOB_ROOT` to an existing
disposable directory or mount the fixture supervisor directory. For the
inline script scenario, explicitly enable both
`GHIDRA_MCP_ALLOW_SCRIPTS` on both the test Ghidra Hand and Java
engine. The acceptance script only prints a marker.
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

## Native firmware entry-typing acceptance

The opt-in `firmware_acceptance` test requires isolated loopback Java,
Ghidra Hand and Analyzer-G instances as above, a configured disposable
workspace and job root, and a synthetic `firmware.fv` containing exactly
two native executable sections: IA32 PEIM and X64 DXE, with consistent
FFS/DEPEX phase metadata. Run:

```sh
ANALYZER_G_TEST_MCP_URL=http://127.0.0.1:8000/mcp \
ANALYZER_G_TEST_WORKSPACE=/path/to/disposable/workspace \
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml \
  --test firmware_acceptance real_firmware_job -- --exact --ignored --nocapture
```

The synthetic job omits stage flags. It asserts automatic linking, public capability gating, private mutation endpoint exclusion,
native import and entry ABI evidence, matching saved signature digests,
reused DomainFile identities, and no repeated entry typing on a new UUID.
This is not acceptance of service-call ABI or full firmware coverage.

### Existing annotated firmware corpus

The ignored `real_existing_firmware_job` test uses only an isolated loopback
stack and a pre-restored disposable project named with the
`analyzer_g_acceptance_` prefix. In addition to the loopback MCP URL and
workspace, set `ANALYZER_G_TEST_PROJECT`, `ANALYZER_G_TEST_EXISTING_FOLDER`,
`ANALYZER_G_TEST_EXISTING_COUNT`, `ANALYZER_G_TEST_FIRMWARE` (workspace-relative)
and `ANALYZER_G_TEST_FIRMWARE_SHA256` (expected source digest). An independently
established missing-executable-mapping count can be supplied as
`ANALYZER_G_TEST_EXISTING_MISSING_MAPPING` (default zero); the test then
requires an explicitly incomplete job rather than successful analysis of
those programs. This verifies corpus accounting, not complete UEFI semantics
or C coverage. Do not use a production or original analyst project.

### Existing-corpus all-stage C-export acceptance

`real_existing_firmware_all_stages_c_export` is a separate strict opt-in
acceptance on a disposable restored corpus, using the same loopback stack
and exact-source environment described above. Set
`ANALYZER_G_TEST_EXISTING_MISSING_MAPPING=0`,
`ANALYZER_G_TEST_EXPECTED_REPAIRS` to the independently established number
of eligible missing mappings, and `ANALYZER_G_TEST_JOB_BUDGET_SECONDS`
to an explicit overall test budget (900–14400 seconds per managed job).
Run the named ignored test only on the approved disposable fixture.
It requires all advertised native recovery, UEFI typing, GUID/table and
service-relation stages and complete C export in one managed job. It checks
all exact source/DomainFile bindings, the retained journal digest, the public
`verify_project_analysis_job` readback, per-program artifacts, and an
identical UUID retry. After release/reopen, a second job with `resume_from`
must reuse all artifact identities and successful functions without a repeat
mapping repair. Missing mappings or any incomplete requested stage fail this
test; a count-only corpus test is not a substitute. This still does not
assert dynamic runtime call resolution or complete flash traversal.
