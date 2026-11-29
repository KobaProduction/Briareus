# External OpenID Connect providers

Gateway is the sole server-side OIDC authority in V1. It validates external access tokens, owns browser authorization and node-role provisioning, and publishes MCP protected-resource metadata. The provider remains the token issuer. Control Panel API obtains verified identity from Gateway over the private network; UI uses same-origin sessions, not an OIDC SDK. Hands have no provider identity inputs.

## Gateway configuration

| Variable | Purpose |
| --- | --- |
| `OIDC_ISSUER_URL` | Exact trusted issuer, including realm/path; HTTPS in production; Team Shared reference if common |
| `OIDC_AUDIENCE` | Independent protected-resource audience (ZITADEL project ID) |
| `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET` | One confidential Web registration, also used for configured introspection |
| `MACHINE_OAUTH_CLIENT_ID`, `MACHINE_OAUTH_CLIENT_SECRET` | Independent machine registration for scoped role provisioning via Client Credentials |
| `OIDC_ROLES_ORGANIZATION_ID` | External organization ID for organization-bound role grants |
| `OIDC_TOKEN_VERIFICATION` | Existing supported verification strategy: JWT (default) or RFC 7662 introspection |
| `OIDC_JWT_ALGORITHMS` | Explicit asymmetric verification allowlist; default RS256; preserve the deployed policy when migrating |
| `BRIAREUS_NODE_ID` | Required node identity and provider role, e.g. tambov or morshansk |

Only Gateway receives these inputs. Scope requests are application-owned. For organization-bound ZITADEL grants the role claim is derived from the audience and the organization identifier; otherwise the generic list claim is `roles`. No operator scope list, role format, claim path, static access/refresh/ID token or provisioning PAT is required. The machine adapter obtains its own scoped access token dynamically. Preserve independent registration permissions. The private service credential `BRIAREUS_SERVICE_TOKEN` is not an OIDC credential.

## Browser and private API contract

Register the exact node HTTPS origin plus `/api/identity/callback` on the confidential Web registration, with Authorization Code + PKCE S256 and refresh support. Gateway validates state, nonce, issuer, signature, audience, role and expiry; it keeps provider tokens server-side. The browser receives an opaque HttpOnly SameSite=Lax session cookie (Secure on HTTPS), a bounded session view and a request nonce. Unsafe requests require exact Origin. Browser session state is bounded and process-local; a Gateway restart requires a new browser session. Logout revokes the local session; it does not promise provider-wide SSO logout.

Control Panel API obtains node ID and public origin through `GET /internal/identity/v1/metadata` at `http://gateway:8000` and verifies external bearer credentials or private browser tickets through `POST /internal/identity/v1/verify`. The private Host and `BRIAREUS_SERVICE_TOKEN` are required. No raw claims, provider tokens or caller-supplied principal headers grant API access. API checks the returned node, required role and expiry, and fails closed on authority failure. Internal routes must not be exposed through public ingress. The private network is a trusted boundary, not mTLS.

Separately registered external MCP clients retain their standard OAuth code/refresh flows directly with the issuer, and present access tokens to Gateway. Gateway is not a general token-exchange proxy or local issuer. See [MCP authorization](oauth-chatgpt.md).

## Coordinated production migration

The prior Rust transport release retains browser-owned PKCE and API-owned verification/provisioning. Do not mix it with the new UI or API. Before publishing/deploying this source, verify the confidential Web registration supports the exact callback, configured introspection and refresh, and the independent machine registration has only the required project permissions. Do not assume a pre-existing introspection-only API client supports a browser code grant. Prepare protected runtime-only references without reading locked secrets; preserve existing registrations until authenticated acceptance. Do not deploy when references are absent.

Bring up the existing Dependencies, then Gateway, API and matching UI on one node at a time; preserve data/encryption keys and existing MCP registrations. Verify public login, reload, refresh, logout, node-role denial, WebSockets and authenticated MCP calls. After acceptance remove old API provider inputs, duplicate node/public-origin inputs, stale Gateway aliases, unused scope and role-format inputs and obsolete Preview entries. Source tests and saved variable metadata do not establish production acceptance. See [deployment](operations/deployment.md) and [Gateway](../services/gateway-rust/README.md).

Reference: [OIDC discovery](https://openid.net/specs/openid-connect-discovery-1_0.html).
