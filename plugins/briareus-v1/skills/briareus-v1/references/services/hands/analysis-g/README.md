# Briareus V1 / Analyzer-G

Provider-neutral analysis facade backed by the existing external Ghidra MCP.
The external engine is not deployed or modified here.

The service uses the node private network, standard telemetry and the same
external OIDC authorization as other Hands.

## Native Rust migration (development branch)

The native Analyzer-G executable uses the existing Ghidra HTTP endpoints
and `/mcp/schema` directly, without the Python MCP bridge. The unchanged
Java engine remains the owner of analysis data. Provider-specific routing
stays in Analyzer-G, not in Ghidra itself.

- `src/engine.rs`: typed native descriptors, explicit trusted origins,
  bounded HTTP responses, deadlines and no implicit request replay.
- `src/projects.rs`: stable path-derived project identities, exclusive
  worker leases and fail-closed state after ambiguous completion. Startup
  requires an idle, exclusively assigned worker pool; it does not adopt
  existing sessions based on project names. Concurrent requests to a busy
  worker are rejected rather than accumulated in an unbounded queue.
- `src/dispatch.rs`: native query/body schema routing, strict program
  selectors, empty-value semantics, and per-action batch timeout budgets.
  Direct untracked script execution is not enabled.
- `src/catalog.rs` and `src/vocabulary.rs`: project-scoped native descriptor
  projection and existing public names and argument aliases. Native
  descriptions remain intact; full legacy metadata/result parity is
  still pending. Opaque source text and data are not rewritten.
- `src/mcp.rs`, `src/config.rs`, `src/main.rs`: shared Rust private MCP
  runtime, audit and telemetry. The development executable binds only to
  loopback, without service discovery registration.

The direct worker configuration is `GHIDRA_MCP_WORKER_URLS` (comma-separated
HTTP origins), `GHIDRA_MCP_AUTH_TOKEN` and `GHIDRA_MCP_TRUSTED_HOSTS`.
The engine endpoints must be explicitly trusted, and non-loopback origins
require a token. The production Python configuration is unchanged.

### Validation

Use the frozen Cargo.lock and Rust 1.95.0:

```sh
cargo fmt --check --manifest-path services/hands/analysis-g/Cargo.toml
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/analysis-g/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

The existing native analyzer CI workflow covers both Analyzer-G and
Analyzer-R. The opt-in real Java acceptance is documented in
[tests/README.md](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/analysis-g/tests/README.md).

The direct catalog was tested with the unchanged external Java source
(7.0.0-headless, Ghidra 12.1.3, 233 native descriptors). It projects 180
native project-scoped operations and six local tools. This is a catalog
coverage measurement, not acceptance of every operation. The real ELF
fixture verifies project/program open, action listing, behavior inspection,
IR, inbound links, annotation write/clear, dry-run rollback and persistence
across close/reopen. Synthetic dry-run support is currently limited to the
verified single-program annotation operations; other native explicit
dry-run contracts remain separate.

### Remaining cutover work

The current Python Dockerfile, Compose and runtime remain in place until
functional parity is achieved. This branch is not deployed. Remaining
work includes full catalog and response parity, project creation/deletion
and recovery, workspace transfers, durable managed jobs, project-scoped
script inventory, worker lifecycle and idle handling, native discovery,
container build and authenticated consumer acceptance. Do not start a
second router against active production workers or existing writable
project volumes. The external Ghidra source tree and project data must not
be migrated or modified as part of replacing this facade.
