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
  native telemetry; Gateway owns public MCP invocation audit, not this Hand.
- `runtime.rs`: resource composition, upstream catalog readiness, private
  HTTP router, discovery registration and graceful telemetry/backend shutdown.
- `main.rs` and `config.rs`: independent Hand identity, environment and
  telemetry settings, private listener address and application entrypoint.

Ghidra Hand exposes native names through its ordinary `/mcp`.
Analyzer-G maps those names, for example `list_functions` to
`list_actions`, without exposing an additional native MCP endpoint.
Project lifecycle, transfer, supervisor and job APIs are forwarded to
the sole Ghidra owner. Read-only catalog search, vocabulary and capability
inspection are exposed through `diagnostics(topic, subject?, limit?)`:
`topic=capabilities|vocabulary|help|search|check`. `help` accepts an exact
published tool name; `search` accepts a bounded query; `check` accepts a
comma-separated list of names. The previous `search_tools`, `check_tools`,
`list_tool_groups`, `load_tool_group` and `get_analysis_vocabulary` public
entries are retired; stale client calls are rejected before native dispatch.
`load_tool_group` was not lazy loading: the catalog is eager. The Ghidra
Hand's native catalog remains unchanged. Required project and program selectors
are enforced before forwarding, with no silent current-program fallback.
Direct synchronous script execution is not public: only Ghidra-owned managed
job tools may execute scripts, subject to native authorization. MCP `tools/list`
and public `diagnostics` refresh from the current Ghidra Hand. A rolling
deployment may update Analyzer-G before its upstream; discovery must not
retain an earlier schema or replay native operations. During startup only,
transient Ghidra MCP transport unavailability gets a bounded 90-second
readiness grace with two-second retries before the listener/discovery starts.
Invalid or ambiguous catalogs fail immediately; no native tool invocation is
retried.

Build and test each owner independently with frozen Cargo locks and Rust 1.95.0:

```sh
cargo test --locked --manifest-path services/hands/analysis-g/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/analysis-g/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/analysis-g/Cargo.toml
```

The two-Hand integration procedure is in [tests/README.md](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/analysis-g/tests/README.md).
For engine inputs, durable state, worker controls and coordinated
ownership cutover see the [Ghidra owner contract](../ghidra/README.md).

## Invocation audit ownership (#594)

Analyzer-G no longer constructs a Hand-level audit publisher or sends
invocation batches to Control Panel API or requires a panel URL for MCP calls. The
Gateway's separately persisted and authenticated public MCP audit is the
source for client request/response history; this facade still emits native
OTLP metrics, spans and diagnostics to its configured collector. The Ghidra
Hand remains the native job/engine owner and preserves its own durable
checkpoints. Deploy this change only after verifying Gateway audit admission,
persistence and administrative readback on the target node. Older Control
Panel MCP Calls history must remain available during the cutover.

The old shared publisher module was removed from HandCore; this Hand
retains direct OTLP telemetry and independent backend communication.
