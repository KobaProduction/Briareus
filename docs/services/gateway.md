# Gateway — V1 public edge

**Owner:** `services/gateway`.

Gateway is the only public receiver of the node's HTTP/MCP routing. It serves Control Panel UI at `/admin/*`, proxies API at `/api/*` and forwards each available MCP Hand at its independent provider endpoint. It also exposes OAuth protected-resource metadata, validates external access tokens and enforces configured host/origin restrictions.

Since #571, Gateway forwards HTTP streams without MCP negotiation or
message rewriting; the Hand owns protocol and sessions. Gateway retains only
transport authorization bindings and limits. Both production nodes were updated
on 2026-12-02; see [#571](https://github.com/KobaProduction/Briareus/issues/571)
for remaining acceptance and configuration cleanup.

Gateway derives its exact MCP Host and Origin policy from its **single
validated public URL**, rather than independently maintained allowlists.
In Coolify, the sole managed route `SERVICE_URL_GATEWAY_8000: /` generates
`SERVICE_URL_GATEWAY`, which is delivered to Gateway as its canonical origin.
Standalone/generic Compose requires the same `SERVICE_URL_GATEWAY` input
explicitly. There is no secondary origin variable or fallback. The Gateway rejects non-matching Host headers (421) and supplied
non-matching Origin headers (403) **before** MCP dispatch; absent/malformed
public routing configuration is not an authorization bypass.

OIDC uses a provider-independent `OIDC_ISSUER_URL`. For nodes sharing the same
issuer, this non-secret URL belongs in Team Shared Variables, with an explicit
Coolify application reference such as `{{team.OIDC_ISSUER_URL}}` in **each**
consuming Gateway resource. `OIDC_AUDIENCE`, role policy and introspection
credentials remain separately owned and must not be inferred from the issuer.
An existing saved application-local value is not automatically migrated when
Git Compose changes; verify the Team reference exists before switching it.

The Control Panel API/UI origins are optional Gateway configuration. Missing
`CONTROL_PANEL_URL` or `CONTROL_PANEL_UI_URL` disables only that administrative
reverse-proxy destination; configured public deployments still enforce the
canonical private host. Gateway continues serving MCP authorization, discovery,
execution and durable audit without the corresponding administration service.

Gateway alone owns external token verification, browser sessions and node-role provisioning. API delegates verification and obtains node/public-origin metadata from its private authenticated Gateway contract. See [OIDC](../oidc.md).

Provider discovery lives in shared libraries consumed by Gateway and API; it is **not another deployment**. A missing optional Hand must be distinguishable from authorization failure and must not disable other providers. Gateway never becomes a local OAuth issuer or an account integration credential store and has no root aggregate MCP Bridge endpoint.

For path contracts and resources see [MCP clients](../oauth-chatgpt.md), [runtime](../core/runtime.md), [Gateway source](../../services/gateway/README.md), and [deployment](../operations/deployment.md).

## MCP audit ownership (operator decision 2026-12-07)

Gateway is the **mandatory** owner of authenticated public MCP request and
response audit. Its durable, bounded journal is always enabled: startup must
open the persistent private volume successfully, and every admitted request
must be recorded before dispatch. No audit mode flags, additional environment
variables, MCP-to-MCP proxy, or Control Panel API write callbacks are used.

The passive JSON-RPC/SSE observer classifies verified tool outcomes without
rewriting upstream streams, and persists the tool identity before completion.
The operator-facing projection filters out protocol-only requests; raw
transport evidence, including HTTP codes, remains private and durable. Internal native Ghidra job and engine diagnostics
remain Hand-owned; Hands export technical metrics and logs independently to
OTLP. Control Panel API is a read client for Gateway's private audit, not an
execution dependency. Historical audit rows remain preserved, but no legacy
Hand-side reporting path is maintained in the new source. See the
[Gateway implementation](../../services/gateway/README.md).
