# Briareus V1 / Analyzer-R

Native Rust forwarding layer over the independently deployed radare2 engine.
The deployment owner directory is `services/hands/analysis-r/`; the runtime
identity remains `analysis` and the private DNS name `analysis-mcp-hand`.
The public Analyzer-R identity and MCP route
(`analysis`, `/analysis/mcp`) forward the native engine tool catalog
without renaming analysis methods. The package and executable are
`briareus-analyzer-r`. The engine is selected by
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

Analyzer-R and the separate radare2 Hand both use the Rust private MCP runtime.
The latter owns the native C/C++ engine and its Rust regression suites.
The native audit uses the shared bounded, payload-omitting Rust reporter,
rather than copying analyzer arguments/results into audit history. The
proxy does not implement new analysis operations, per-project state,
a decompiler implementation in the proxy, or migration of Ghidra databases.
The [radare2 owner](../radare2/README.md) packages both r2ghidra and r2dec;
use the existing `list_decompilers`, `use_decompiler(name=...)` and
`decompile_function` methods to select and compare them. Keep the independent
radare2 backend and its data intact during Analyzer-R deployment; verify
runtime and authenticated consumer behavior separately.
