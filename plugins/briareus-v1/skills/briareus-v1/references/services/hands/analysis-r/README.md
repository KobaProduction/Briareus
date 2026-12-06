# Briareus V1 / Analyzer-R

Native Rust forwarding layer over the independently deployed radare2 engine.
The deployment owner directory is `services/hands/analysis-r/`; the runtime
identity is `analysis-r` and the private DNS name is `analysis-r-mcp-hand`.
The public MCP route is `/analysis/analysis-r/mcp`. The Hand forwards the
existing engine tool catalog without renaming or replacing analysis methods.
The former unsuffixed MCP endpoint is retired; reconnect clients using the
explicit route. During coordinated rollout the radare2 Hand accepts the old
private proxy marker to avoid duplicate audit events. The engine is selected by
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
rather than copying analyzer arguments/results into audit history. This
transition does not implement new analysis operations, per-project state,
a decompiler implementation in the proxy, or migration of Ghidra databases.
The [radare2 owner](../radare2/README.md) packages both r2ghidra and r2dec;
use the existing `list_decompilers`, `use_decompiler(name=...)` and
`decompile_function` methods to select and compare them. Keep the independent
radare2 backend and its data intact during Analyzer-R deployment; verify
runtime and authenticated consumer behavior separately.
