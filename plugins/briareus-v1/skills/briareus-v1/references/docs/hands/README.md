# MCP Hands — V1

Each Hand is an independently packaged, optionally deployed MCP application
under `services/hands/`. It owns its capability, public tool contract, runtime
policy, data and lifecycle. Gateway provides public ingress, external identity
validation, discovery and MCP routing. Control Panel is an optional
administration client, not an execution or authorization dependency. See the
accepted [runtime boundary](../core/runtime.md#runtime-independence-from-control-panel).

## Find the owner

Use the source tree and service-owned Compose files to discover current Hands.
The canonical implementation and operational contract live with each owner
under `services/hands/**/README.md`; cross-Hand behavior belongs in the focused
documents in this directory. Do not maintain a second static Hand inventory,
count or deployment-status list here. A source directory or catalog entry does
not prove that a Hand is installed, connected, enabled or callable.

See [WayLane](../../services/hands/infrastructure/waylane/README.md) for panel accounts, subscription diagnostics and node operations.

## MCP operation contract

Before a call, inspect the live tool list and input schema, confirm the exact
resource/account/workspace/repository target, and follow the selected Hand's
current authorization and provider policy. Tool visibility is not permission.
A Hand enforces its own write/approval policy; shared decision types do not
turn into a platform-wide approval requirement. Do not pass credentials or
secrets through tool arguments unless the owner's contract explicitly requires
it, and never echo secret values in results or diagnostics.

For checkout, publish/merge, OAuth reconnect, browser mutation, privileged
Coolify operations or other uncertain writes, consult the relevant
[failure-prevention guide](troubleshooting/README.md). Classify client, Gateway,
discovery, Hand, provider and job state before retrying. Never replay a write
that may already have completed or restart unrelated services as a generic
recovery step.

## Runtime and deployment boundaries

Provider credentials and execution policies remain with their enforcing Hands.
The Control Panel administers them through authenticated private owner APIs;
it does not resolve credentials for MCP calls or read another Hand's schema.
Gateway owns the durable public MCP invocation journal. Server combines files,
terminal execution and jobs; do not create separate Files, Terminal or Curl
MCP services. Internal Hand `/mcp` endpoints are not public Gateway paths.

Each service/Hand owns its Compose entrypoint, image/build inputs, lockfile and
Watch Path. A shared-library change affects only its actual consumers. Use the
[service directory](https://github.com/KobaProduction/Briareus/blob/v1/services/hands) and the specific owner README rather
than copying service inventories into this document.
