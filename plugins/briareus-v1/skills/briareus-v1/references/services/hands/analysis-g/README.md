# Briareus V1 / Analyzer-G

Native Rust MCP facade for the external Java Ghidra engine. Analyzer-G owns
project routing, public MCP tools, transfers, audit and telemetry; Ghidra
remains the only writer of its persistent analysis databases.

## Native migration candidate

The service's Dockerfile and both Compose definitions in this development
branch use Rust only. The previous Analyzer-G Python package and its
dependency lock are removed. The external Ghidra repository and its separate
Ghidra Hand are unchanged.

- `engine.rs`, `dispatch.rs`, `catalog.rs`, `vocabulary.rs`: direct typed REST
  descriptors, explicit program selection, existing public tool aliases,
  bounded HTTP responses, deadlines and no automatic request replay.
- `projects.rs`, `project_storage.rs`: stable project identifiers, exclusive
  worker leases, verified create/delete and close, archive restore reconciliation,
  disable/enable and fail-closed uncertain state. The engine's native create
  can replace old project storage; read-only checks of both marker and repository
  are required before creation and after deletion. The router never writes
  project databases directly.
- `transfer.rs`: five native workspace transfer operations, bounded chunks,
  upload SHA-256 verification, download length/offset checks, locally computed
  download SHA-256 and confined atomic file publication. Failed downloads retain
  the native export; ambiguous requests retain staging and quarantine the worker.
- `supervisor.rs`: existing engine FIFO protocol for restart, stop, start and heap
  changes. Verify PID generation and idle readback before releasing routing;
  an unconfirmed command is observed rather than resent. Busy workers reject
  disruptive controls until their active operations finish or are cancelled.
- `mcp.rs`, `config.rs`, `main.rs`: shared Rust private MCP runtime, audit and
  telemetry. The candidate does not register with shared service discovery.

The native worker contract is `GHIDRA_MCP_WORKER_URLS` (ordered comma-separated
HTTP origins), `GHIDRA_MCP_TRUSTED_HOSTS` and `GHIDRA_MCP_AUTH_TOKEN`. Non-loopback
deployment also requires `BRIAREUS_SERVICE_TOKEN` and explicit
`GHIDRA_MCP_EXCLUSIVE_WORKERS=true`. That flag is an operator assertion, not a
distributed lock. The old Python bridge and this candidate must never route
the same workers concurrently. Startup requires an idle worker pool.

`SERVER_MOUNT_PATH` enables transfers. `FILE_UPLOAD_MAX_BYTES` defaults to 8 GiB.
Uploads use native REST staging; the old raw-upload endpoint belonged to the
Python bridge and is not required by the Rust process. The existing external
project volume (`GHIDRA_PROJECTS_VOLUME`) is mounted read-only at `/projects`
and verified against the engine's declared project root. The existing data
volume's `bridge` subdirectory (`GHIDRA_DATA_VOLUME`) is mounted at
`/run/ghidra-control` for the established supervisor protocol. No new project
storage is created by the Compose definition. Verify those volume identities,
the supported Compose subpath syntax and worker order before starting the
candidate.

## Validation

Use the frozen Cargo.lock and Rust 1.95.0:

```sh
cargo fmt --check --manifest-path services/hands/analysis-g/Cargo.toml
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/analysis-g/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

The existing native analyzer CI workflow covers Analyzer-G and Analyzer-R.
The opt-in real Java acceptance is documented in [tests/README.md](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/analysis-g/tests/README.md).
The unchanged Java source (7.0.0-headless, Ghidra 12.1.3, 233 native descriptors)
has been exercised through the Rust MCP process: native project lifecycle,
program open, action listing, behavior inspection, IR, inbound links,
annotation write/clear, dry-run rollback and persistence, ELF staging,
GZF export/reimport, GAR archive/restore and temporary-file cleanup.
Default Rust tests exercise cancellation, invalid offsets, path confinement,
orphaned project storage, false-success deletion and supervisor generation
reconciliation. Catalog registration is not functional acceptance of every tool.

## Single-router topology

The Control Panel uses the semantic Analyzer-G MCP interface. The separate
Ghidra Hand uses the native-name compatibility view at `/native/mcp`.
Both views share the same project pool, leases, transfers and supervisor
state; the native-name view is restricted to the same implemented endpoints.
The candidate external dependency Compose retains only the Java engine and
its existing data volumes, removing the Python Bridge service. The external
Ghidra source tree is unchanged.

Session timeout settings use the existing
`project_session_settings.json` in the mounted supervisor directory.
Idle release saves all open programs first and closes only a confirmed
idle, successfully saved project. A failed save or ambiguous operation
does not release worker ownership.

## Cutover remains blocked

Do not deploy this branch to the production pool yet. The candidate routes
both consumers to the same native process, but managed script jobs,
project-scoped script inventory, durable recovery state across process
restart, remaining public contract parity and actual container/Coolify
acceptance are not complete. The native catalog is eager; group
listing/loading reports implemented tools, and global unload is not
implemented. Service discovery remains disabled deliberately.

Ambiguous operations may leave native stages until explicit recovery.
Worker supervisor acceptance currently uses deterministic protocol fixtures,
not the deployed supervisor. No production service or project database has
been modified by the migration.
