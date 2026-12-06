# Briareus V1 / Analyzer-G

Native Rust semantic MCP decorator over the independently deployed
[Ghidra Hand](../ghidra/README.md). Analyzer-G does not connect to Java
workers, manage projects, own file transfer or job execution, or mount
Ghidra storage. Its existing service identity and public MCP route remain
`analysis-g` and `/analysis-g/mcp`.

- `backend.rs`: bounded MCP transport to the actual Ghidra Hand endpoint
  selected by `GHIDRA_MCP_URL` (default
  `http://ghidra-mcp-hand:8000/mcp`). No automatic replay of native calls.
- `catalog.rs` and `vocabulary.rs`: semantic projection of the native tool
  catalog, argument names, group names and structured result keys.
  Code, paths, data, symbols and retained job output are not rewritten.
- `mcp.rs`: public forwarding, caller-facing result/error projection,
  audit and telemetry; no project or worker implementation.
- `main.rs` and `config.rs`: independent Hand identity, private HTTP
  listener and shared discovery. Publish only after upstream catalog readiness.

Ghidra Hand exposes native names through its ordinary `/mcp`.
Analyzer-G maps those names, for example `list_functions` to
`list_actions`, without exposing an additional native MCP endpoint.
Project lifecycle, transfer, supervisor and job APIs are forwarded to
the sole Ghidra owner. Catalog search and terminology are presentation
operations over the projected public catalog. MCP `tools/list` and explicit
catalog discovery (`search_tools`, `check_tools`, `list_tool_groups`,
`load_tool_group`) refresh it from the current Ghidra Hand. A rolling
deployment may update Analyzer-G before its upstream; discovery must not
retain an earlier schema or replay native operations.

Build and test each owner independently with frozen Cargo locks and Rust 1.95.0:

```sh
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/analysis-g/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

The two-Hand integration procedure is in [tests/README.md](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/analysis-g/tests/README.md).
For engine inputs, durable state, worker controls and coordinated
ownership cutover see the [Ghidra owner contract](../ghidra/README.md).
