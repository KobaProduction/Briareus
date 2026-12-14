# Node identity and external authorization — V1

## Separate node deployments

Each V1 installation is a **single-server node**, with its own Gateway, Control Panel UI/API, selected Hands, PostgreSQL data, private network and persistent workspaces. `BRIAREUS_NODE_ID` is the required node name and **external identity-provider role**; it is independent of the node's public DNS origin. Only Gateway is configured with this value; API retrieves it through the authenticated private contract, for example `tambov` or `morshansk`.

Different nodes share a configured external OIDC issuer but **not** their node role, physical database, persistent volumes, environment Destination or browser profile. Preserve the exact registered `/admin/` callback URI per node on its public PKCE client. The provider role is assigned by an administrator; a successful browser sign-in alone does not grant access to every node.

This is the current V1 node identity contract. Optional future multi-Node/Project management ideas are documented separately in [product direction](../core/product-direction.md); they are not implemented by this contract.

## Provisioning and resource verification

Gateway prepares an existing or missing node role using the existing protected service-account provisioning token before readiness. Existing provider assignments are preserved. Failed provisioning blocks Gateway readiness; API requires authenticated Gateway metadata before startup.

Gateway owns browser Authorization Code + PKCE, server-side token renewal and session revocation. API delegates external token or private ticket verification to Gateway, and rejects missing grants, invalid node context or expired identity. MCP clients are separately preregistered and own their own OAuth refresh lifecycle. See [OIDC](../oidc.md).

## Operational checks

Check the actual identity provider's registered client callbacks, node grants, startup readiness and authenticated MCP call. Do not expose the token, issuer secret or provider error payload during diagnostics. Prefer sanitized rejection categories and request time; a `401` from Gateway is not proof that Server/Hand is unhealthy.

Detailed contracts: [OIDC](../oidc.md), [MCP/ChatGPT authorization](../oauth-chatgpt.md), [configuration](configuration.md), [Control Panel](../services/control-panel.md).
