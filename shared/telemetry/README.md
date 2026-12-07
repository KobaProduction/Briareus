# Briareus telemetry

This leaf owns the native `briareus-telemetry` crate used by Gateway,
Control Panel API and Hands through their explicit Cargo dependencies, plus
the retained Python `briareus_telemetry` compatibility/test module. Follow
[shared dependency and Watch Path ownership](../../docs/operations/build-and-watch-paths.md);
this library has no independent deployment watch.

`DEPLOYMENT_ENVIRONMENT` is required and identifies the deployment in
`deployment.environment.name`. Use an operator-assigned name of up to 63 characters:
lowercase letters, digits, dots, underscores and hyphens, starting with a letter or digit.

MCP observability distinguishes application failures from rejected tool calls.
An invalid request (for example a workspace-escaping `cwd`, an unrecognized
account alias, or an unmatched Serena replacement) is still an MCP tool error
to the agent and is retained as an `error` in the invocation audit. In the retained Python compatibility tests, explicitly
classified FastMCP caller rejections log `WARNING` and increment
`mcp.tool.rejections` instead of `mcp.tool.errors`. The regular call count and
duration metrics still include them. Genuine service, network, and process
failures remain `ERROR` and increment `mcp.tool.errors`. Rejections are marked
with `mcp.outcome=caller_rejected` in metric attributes; this classification
never changes tool authorization, path checks, or the MCP `is_error` result.

## Native runtime

The `briareus-telemetry` crate owns the common bounded OTLP/HTTP SDK exporters,
configuration, collector authentication and lifecycle. Gateway and Hand core
use independent instruments over those providers, with no raw user credentials,
request paths, tool payloads or provider errors in their own telemetry.
Native diagnostics share a typed severity mapping that populates both the
OTLP severity number and text. Classified Hand caller rejections emit
`WARNING` (13); runtime failures emit `ERROR` (17), matching the existing
SigNoz textual filters. MCP error results and audit statuses are unchanged.
Empty endpoint disables all exporters. Native images copy only the native
manifest and source file.

Native Hand caller rejection classification is explicit and operation-scoped;
it does not redefine all HTTP 4xx responses. A known selected-resource or
credential rejection retains the original error category. Internal policy,
transport, invalid-response and unknown execution failures remain ERROR.
See [Hand error semantics](../hand-core/README.md#error-semantics).
