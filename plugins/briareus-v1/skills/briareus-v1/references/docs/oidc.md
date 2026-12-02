# External OpenID Connect providers

Gateway is the sole server-side OIDC authority in V1. It validates external access tokens, owns browser authorization and node-role provisioning, and publishes MCP protected-resource metadata. The provider remains the token issuer. Control Panel API obtains verified identity from Gateway over the private network; UI uses same-origin sessions, not an OIDC SDK. Hands have no provider identity inputs.

## Gateway configuration

| Variable | Purpose |
| --- | --- |
| `OIDC_ISSUER_URL` | Exact trusted issuer, including realm/path; HTTPS in production; Team Shared reference if common |
| `OIDC_AUDIENCE` | Independent protected-resource audience (ZITADEL project ID) |
| `OIDC_CLIENT_ID` | Existing public PKCE registration; no client secret |
| `MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL` | Protected ZITADEL API application key JSON, required in introspection mode; same contract as Remote Device Commander |
| `OIDC_PROVISIONING_TOKEN` | Existing protected service-account token for idempotent node-role provisioning |
| `OIDC_ROLES_ORGANIZATION_ID` | External organization ID for organization-bound role grants |
| `OIDC_TOKEN_VERIFICATION` | Existing supported verification strategy: JWT (default) or RFC 7662 introspection |
| `OIDC_JWT_ALGORITHMS` | Explicit asymmetric verification allowlist; default RS256; preserve the deployed policy when migrating |
| `BRIAREUS_NODE_ID` | Required node identity and provider role, e.g. tambov or morshansk |

Only Gateway receives these inputs. For Briareus V1, `OIDC_AUDIENCE`, `OIDC_CLIENT_ID`, `OIDC_ROLES_ORGANIZATION_ID`, `OIDC_JWT_ALGORITHMS`, and `OIDC_TOKEN_VERIFICATION` are common project Shared Variables, supplied through runtime-only `{{project.KEY}}` references. The common issuer remains Team-scoped; node identity and public origin remain node-specific. Scope requests are application-owned. For organization-bound ZITADEL grants the role claim is derived from the audience and the organization identifier; otherwise the generic list claim is `roles`. No operator scope list, role format, claim path or static user access/refresh/ID token is required. Reuse the existing provisioning service-account token. Where both nodes use the same project-owned credential, store it once in the project Shared Variable `ZITADEL_PROVISIONING_TOKEN` and supply `OIDC_PROVISIONING_TOKEN` through `{{project.ZITADEL_PROVISIONING_TOKEN}}`. Preserve the existing working references until the new reference is applied and verified. It is not a browser or resource client secret. Preserve independent registration permissions. The private service credential `BRIAREUS_SERVICE_TOKEN` is not an OIDC credential.

## Node role provisioning adapter

The external OIDC verifier is provider-neutral. Automatic project-role
provisioning is currently implemented by the ZITADEL adapter behind the
Gateway application port. A different provider requires its own compatible
adapter before production startup is supported; do not treat generic token
verification as proof of provisioning compatibility. A conflicting creation
response is accepted only after verifying that the exact project role exists.
The ZITADEL adapter accepts the exact equality-filtered, project-scoped
lookup count of one when the provider omits the role rows; explicit mismatched
rows, invalid counts and ambiguous counts are not accepted as proof.

## Browser and private API contract

Reuse the registered exact node HTTPS origin plus `/admin/` on the existing public client, with Authorization Code + PKCE S256 and refresh support. Gateway intercepts callback query parameters on that path; ordinary panel navigation is served by UI. No new registration, callback URL or client authentication method is needed. Gateway validates state, nonce, issuer, signature, audience, role and expiry; it keeps provider tokens server-side. For ZITADEL organization-bound grants, ID tokens include the issuer's project application audiences. Gateway accepts that expansion only for its server-side code exchange, with a signed authorized party matching the configured public client, the configured project in the audience, and the matching access-token hash and independently verified access-token identity. Generic OIDC retains strict single-client audience verification. Browser login rejection logs contain fixed reason categories only; no provider response, credentials or identity claims. The browser receives an opaque HttpOnly SameSite=Lax session cookie (Secure on HTTPS), a bounded session view and a request nonce. Unsafe requests require exact Origin. Browser session state is bounded and process-local; a Gateway restart requires a new browser session. Logout revokes the local session; it does not promise provider-wide SSO logout.

Control Panel API obtains node ID and public origin through `GET /internal/identity/v1/metadata` at `http://gateway:8000` and verifies external bearer credentials or private browser tickets through `POST /internal/identity/v1/verify`. The private Host and `BRIAREUS_SERVICE_TOKEN` are required. No raw claims, provider tokens or caller-supplied principal headers grant API access. API checks the returned node, required role and expiry, and fails closed on authority failure. Internal routes must not be exposed through public ingress. The private network is a trusted boundary, not mTLS.

Separately registered external MCP clients retain their standard OAuth code/refresh flows directly with the issuer, and present access tokens to Gateway. Gateway is not a general token-exchange proxy or local issuer. See [MCP authorization](oauth-chatgpt.md).

## Coordinated production migration

The earlier Rust Gateway identity cutover was completed on Tambov and Morshansk
on 2026-11-30. Its deployed machine authentication used
`MACHINE_OAUTH_CLIENT_ID` and `MACHINE_OAUTH_CLIENT_SECRET`.
The #571 Gateway replaces these two inputs with
`MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL`, following
[Remote Device Commander](https://github.com/KobaProduction/remote-device-commander/blob/main/README.md).
The replacement was deployed on Morshansk and Tambov on 2026-12-02; representative authenticated MCP calls passed. Remaining consumer acceptance and obsolete credential cleanup are tracked in [#571](https://github.com/KobaProduction/Briareus/issues/571).

For introspection, provision or reuse an independently registered ZITADEL API
application configured for private-key JWT authentication. Its application key
export contains `type: application`, `clientId`, `appId`, `keyId` and an RSA
private key. Both Briareus V1 Gateways use the same project-owned API
application. Store the complete JSON once in the protected project Shared
Variable; each Gateway references `{{project.MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL}}`
as runtime-only ENV. Do not duplicate the project credential in node environments. The machine client ID is parsed from the application JSON; do not configure an additional machine client ID. The key signs a fresh RS256 client assertion with `kid`,
`iss = sub = clientId`, `aud = OIDC_ISSUER_URL`, a 60-second lifetime and
a unique `jti`. The request uses RFC 7523 assertion fields, not HTTP Basic;
the discovered endpoint must share the issuer origin. The public PKCE
registration, project audience, node-role policy, provisioning token and
private service token are independent and unchanged. JWT access-token
verification mode does not need this machine key. There is no client-secret
fallback. Remove old saved machine inputs only after successful coordinated
cutover; do not revoke keys used by the running deployment prematurely.

For subsequent coordinated updates, validate canonical settings and protected references before publication. Update one node at a time; deploy Dependencies only when needed, then Gateway, API and matching UI as required. Preserve data, encryption keys and existing MCP registrations. Verify public login, reload, refresh, logout, node-role denial, WebSockets and authenticated MCP calls. Remove obsolete saved inputs only after checking consumers and actual Compose; verify the new running environment independently. Browser login, session reload and protected API access were accepted on both nodes, but live refresh-token rotation and the complete negative-authorization matrix are separate acceptance checks. See [deployment](operations/deployment.md), [Gateway](../services/gateway/README.md) and [migration receipts](https://github.com/KobaProduction/Briareus/issues/561).

Reference: [OIDC discovery](https://openid.net/specs/openid-connect-discovery-1_0.html).
