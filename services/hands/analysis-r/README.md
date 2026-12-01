# Briareus V1 / Analyzer-R

Native Rust forwarding layer over the independently deployed radare2 engine.
The deployment owner directory is `services/hands/analysis-r/`; the runtime
identity remains `analysis` and the private DNS name `analysis-mcp-hand`.
This migration preserves the existing public Analyzer-R identity and MCP route
(`analysis`, `/analysis/mcp`) and forwards the existing engine tool catalog
without renaming or replacing analysis methods. The engine is selected by
`RADARE2_MCP_URL` (default private radare2 service). The public API redesign,
native-backend isolation and further semantic analysis improvements belong to later stages of
[#567](https://github.com/KobaProduction/Briareus/issues/567).

- `src/config.rs` validates process configuration and reads identity from the
  shared service catalog.
- `src/backend.rs` owns the cached upstream tool catalog and single persistent
  serialized MCP session. A failed or interrupted dispatched request is not
  automatically retried.
- `src/mcp.rs` serves the current MCP catalog and preserves structured results,
  text and caller-facing errors. `list_files` before `open_file` remains a
  caller-state rejection; the public proxy audits it without a second warning.
- `src/main.rs` composes the shared private HTTP runtime, discovery, audit and
  telemetry. The existing private alias, port and network are unchanged.

Use the frozen `Cargo.lock` with Rust 1.95.0:

```sh
cargo fmt --check --manifest-path services/hands/analysis-r/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/analysis-r/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/analysis-r/Cargo.toml
```

The former Python forwarding implementation and its obsolete reference tests
are retired. Rust is the sole Analyzer-R implementation; the separate radare2
backend retains its own runtime and tests.
The native audit uses the shared bounded, payload-omitting Rust reporter,
rather than copying analyzer arguments/results into audit history. The Rust project registry is available through the operator-only
`briareus-analyzer project import|inspect|graph|annotations` CLI.
It imports a verified extracted-firmware workspace into an explicit immutable
revision of a private local store, independently of native analysis checkpoints.
It models program identity, address spaces and dispatch evidence without adding
public MCP methods. Per-client project selection, automatic publication/call
resolution and live registry-to-engine integration remain tracked in #567.
The proxy does not implement its own decompiler or Ghidra database migration.
The [radare2 owner](../radare2/README.md) packages both r2ghidra and r2dec;
use the existing `list_decompilers`, `use_decompiler(name=...)` and
`decompile_function` methods to select and compare them. Keep the independent
radare2 backend and its data intact during Analyzer-R deployment; verify
runtime and authenticated consumer behavior separately.
