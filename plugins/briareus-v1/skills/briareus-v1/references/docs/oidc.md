# External OpenID Connect providers

Gateway is the sole server-side OIDC authority in V1. It validates external access tokens, owns browser authorization and node-role provisioning, and publishes MCP protected-resource metadata. The provider remains the token issuer. Control Panel API obtains verified identity from Gateway over the private network; UI uses same-origin sessions, not an OIDC SDK. Hands have no provider identity inputs.

## Gateway configuration

| Variable | Purpose |
| --- | --- |
| `OIDC_ISSUER_URL` | Exact trusted issuer, including realm/path; HTTPS in production; Team Shared reference if common |
| `OIDC_AUDIENCE` | Independent protected-resource audience (ZITADEL project ID) |
| `OIDC_PANEL_CLIENT_ID` | Existing public PKCE registration; no client secret |
| `OIDC_INTROSPECTION_CLIENT_ID`, `OIDC_INTROSPECTION_CLIENT_SECRET` | Existing independent confidential resource client, required only for introspection |
| `OIDC_PROVISIONING_TOKEN` | Existing protected service-account token for idempotent node-role provisioning |
| `OIDC_ROLES_ORGANIZATION_ID` | External organization ID for organization-bound role grants |
| `OIDC_TOKEN_VERIFICATION` | Existing supported verification strategy: JWT (default) or RFC 7662 introspection |
| `OIDC_JWT_ALGORITHMS` | Explicit asymmetric verification allowlist; default RS256; preserve the deployed policy when migrating |
| `BRIAREUS_NODE_ID` | Required node identity and provider role, e.g. tambov or morshansk |

Only Gateway receives these inputs. Scope requests are application-owned. For organization-bound ZITADEL grants the role claim is derived from the audience and the organization identifier; otherwise the generic list claim is `roles`. No operator scope list, role format, claim path or static user access/refresh/ID token is required. Reuse the existing provisioning service-account token through its protected environment-scoped reference. It is not a browser or resource client secret. Preserve independent registration permissions. The private service credential `BRIAREUS_SERVICE_TOKEN` is not an OIDC credential.

## Browser and private API contract

Reuse the registered exact node HTTPS origin plus `/admin/` on the existing public client, with Authorization Code + PKCE S256 and refresh support. Gateway intercepts callback query parameters on that path; ordinary panel navigation is served by UI. No new registration, callback URL or client authentication method is needed. Gateway validates state, nonce, issuer, signature, audience, role and expiry; it keeps provider tokens server-side. For ZITADEL organization-bound grants, ID tokens include the issuer's project application audiences. Gateway accepts that expansion only for its server-side code exchange, with a signed authorized party matching the configured public client, the configured project in the audience, and the matching access-token hash and independently verified access-token identity. Generic OIDC retains strict single-client audience verification. Browser login rejection logs contain fixed reason categories only; no provider response, credentials or identity claims. The browser receives an opaque HttpOnly SameSite=Lax session cookie (Secure on HTTPS), a bounded session view and a request nonce. Unsafe requests require exact Origin. Browser session state is bounded and process-local; a Gateway restart requires a new browser session. Logout revokes the local session; it does not promise provider-wide SSO logout.

Control Panel API obtains node ID and public origin through `GET /internal/identity/v1/metadata` at `http://gateway:8000` and verifies external bearer credentials or private browser tickets through `POST /internal/identity/v1/verify`. The private Host and `BRIAREUS_SERVICE_TOKEN` are required. No raw claims, provider tokens or caller-supplied principal headers grant API access. API checks the returned node, required role and expiry, and fails closed on authority failure. Internal routes must not be exposed through public ingress. The private network is a trusted boundary, not mTLS.

Separately registered external MCP clients retain their standard OAuth code/refresh flows directly with the issuer, and present access tokens to Gateway. Gateway is not a general token-exchange proxy or local issuer. See [MCP authorization](oauth-chatgpt.md).

## Coordinated production migration

The prior Rust transport release retains browser-owned PKCE and API-owned verification/provisioning. Do not mix it with the new UI or API. Before publishing/deploying, preserve the existing public PKCE client ID and its registered callback, independent introspection pair, and provisioning token. Move the API-owned public ID and protected provisioning reference to Gateway. Retain the existing introspection pair under its deployed keys; do not rename, copy, unlock, read or rotate the protected secret. The operation-specific names are a deliberate migration exception to the general naming standard, not duplicate aliases. A future canonical rename requires an approved supported secret migration; it is not a prerequisite for centralization. No provider registration or privilege changes are part of this migration. Prepare protected runtime-only references without reading locked secrets. Do not deploy when required inputs are absent.

Bring up the existing Dependencies, then Gateway, API and matching UI on one node at a time; preserve data/encryption keys and existing MCP registrations. Verify public login, reload, refresh, logout, node-role denial, WebSockets and authenticated MCP calls. After acceptance remove old API provider inputs, duplicate node/public-origin inputs, stale Gateway aliases, unused scope and role-format inputs and obsolete Preview entries. Source tests and saved variable metadata do not establish production acceptance. See [deployment](operations/deployment.md) and [Gateway](../services/gateway-rust/README.md).

Reference: [OIDC discovery](https://openid.net/specs/openid-connect-discovery-1_0.html).
