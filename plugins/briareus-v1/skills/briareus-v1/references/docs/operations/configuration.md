# V1 configuration owners and secrets

This is an **ownership map**, not a copy of real Coolify variable values.

| Owner | Key configuration | Rule |
| --- | --- | --- |
| Gateway only | `BRIAREUS_NODE_ID`, public origin, `OIDC_ISSUER_URL`, `OIDC_AUDIENCE`, `OIDC_ROLES_ORGANIZATION_ID` | Sole identity authority; derived roles/scopes |
| Gateway only | `OIDC_CLIENT_ID` | Existing public PKCE client, no secret |
| Gateway only | `MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL` | Project Shared Variable for the common API application JSON key; runtime-only references; independent of public client and provisioning |
| Gateway only | `OIDC_PROVISIONING_TOKEN` | Project-scoped protected service-account token when shared by both nodes; preserve node-specific credentials when genuinely distinct |
| Internal services | `BRIAREUS_SERVICE_TOKEN` | Separate shared private credential; recreate consumers after rotation. Skills Manager derives a separate encryption purpose from this existing credential for webhook secrets stored in its own registry. Re-seal webhook credentials before rotating the service token; there is no per-webhook ENV key. |
| Dependencies + API + Skills Manager + owner-backed GitHub, GitLab, Coolify, Grafana and SigNoz Hands | `POSTGRES_DATABASE`, `POSTGRES_USERNAME`, `POSTGRES_PASSWORD` | Existing node PostgreSQL database and node Shared password; the operator deliberately reuses `postgres` across all Hands, with separate logical schemas but not separate database access grants |
| Dependencies + consumers | Valkey ACL credentials and private URLs | Cache/discovery, not user authority |
| Provider / Chromium | `CHROMIUM_MEMORY_LIMIT`, `CHROMIUM_SHM_SIZE` (default `4g`) and configured swap policy | Independent browser provider resource; live changes require separate verification |
| Dependencies + Gateway | `CLICKHOUSE_PASSWORD` | Environment Shared Variable, unique per node; internal address `http://clickhouse:8123` and user `briareus_mcp` are fixed defaults, not additional Shared Variables |
| Serena Rust Hand + external Serena provider | `SERENA_MAX_PROCESSES` (`0` = unlimited), `SERENA_IDLE_SECONDS`, `SERENA_REAP_INTERVAL_SECONDS`, shared `SERENA_STATE_VOLUME`, and `SERENA_HAND_MEMORY_LIMIT` (Hand Compose cgroup) | The provider is an independently deployed runtime with its own memory cgroup and operator configuration. The legacy `SERENA_MEMORY_LIMIT` environment entry is not consumed by the Briareus Rust Hand; do not treat the provider as a Briareus Engine. |
| Playwright | `BROWSER_CLICK_TIMEOUT_MS`, CDP connect/reconnect and idle cleanup settings | Runtime behavior, not Chromium cgroup |
| radare2 Hand + external provider | `RADARE2_PROVIDER_TOKEN` (dedicated protected credential), private `RADARE2_PROVIDER_URL`; engine-only `RADARE2_WORKSPACE_VOLUME`, `RADARE2_STATE_VOLUME` | Actual existing external volumes; no engine mounts in Hand |
| Appium Hand | Existing node `POSTGRES_*`, existing shared `BRIAREUS_SERVICE_TOKEN` for inbound Panel administration | Appium owns revisioned profiles in its own schema; API is an authorized editor, not runtime storage. No static profile seed or external file bind |
| Provider Hands | Provider account selectors, scoped policies and upstream URLs | Credentials and runtime policies are stored in each Hand's schema in the node's shared PostgreSQL database through the shared provider-account contract; the Panel is an authenticated management client. Follow [runtime ownership](../core/runtime.md#runtime-independence-from-control-panel) |

For a shared external OIDC provider, put the **non-secret** `OIDC_ISSUER_URL` in
Team Shared Variables and supply it to each explicitly authorized consuming
Gateway through its own `${OIDC_ISSUER_URL:?}` application variable
(reference `{{team.OIDC_ISSUER_URL}}`). The common `OIDC_AUDIENCE`, `OIDC_CLIENT_ID`, `OIDC_ROLES_ORGANIZATION_ID`, `OIDC_JWT_ALGORITHMS`, and `OIDC_TOKEN_VERIFICATION` belong at project scope, with runtime-only `{{project.KEY}}` references. Environment scope is for node-specific values. Verify actual equality and ownership before consolidating existing credentials. Role mappings and scopes are derived; the supported verification strategy and algorithm allowlist preserve the deployed policy.
Do not place ZITADEL admin credentials or resource-server introspection
credentials at Team scope solely because the issuer URL is shared. Team Shared
values are not inherited automatically; check each reference when changing scope.

Configured public addresses, node names and non-secret deployment labels belong to application runtime variables. Secret **values** must be protected; no raw tokens/keys in Git, docs, logs, pasted commands, or build artifacts. OIDC external HTTPS, audience and project-role semantics: [OIDC](../oidc.md), [MCP OAuth](../oauth-chatgpt.md).

`DEPLOYMENT_ENVIRONMENT` determines deployment labels and network/volume namespaces. V1 supports validated named deployment namespaces, including `development`, `staging`, `production`, `test` and `morshansk`. Multiple nodes must not share the same physical persistent volumes solely because their environment names match.

### Coolify provider account permissions

Coolify API token abilities are not interchangeable: `read` lists safe metadata,
`read:sensitive` permits runtime logs and nonlocked application-local values,
and `deploy` permits queued restart/deploy actions. A Coolify 403 response now identifies the required API permission and possible owner/scope restrictions without exposing the token. Shared Variables are
**never** returned raw; even an administrator sees only status/length or a
bounded 2+2 mask through this Hand. Reading an application-local value
requires a separately confirmed, scoped one-time MCP challenge and explicit
operator permission. Locked/Shared values remain blocked. See the
[Coolify Hand security contract](../../services/hands/infrastructure/coolify/README.md).

A Coolify 403 may indicate missing abilities, insufficient team role, selected
resource scope, or an API IP allowlist. Do not work around it with another
account or a root token without explicit operator authorization.

For exact service environment requirements and defaults, inspect the owner native Rust settings sources and `docker-compose.yaml`, generated Coolify Compose and saved Coolify resource configuration. These layers can differ; do not infer live state from this document.

### Native provider naming cutover

The Ghidra external Compose service is `ghidra-provider` (formerly
`ghidra-engine`). Update the Coolify dependency service and any DNS/host
allowlists or explicit worker URLs that reference the old service name together.
The existing external `ghidra-data`, `ghidra-projects`, and `koba-artifacts`
volumes must remain attached to the replacement service; never create fresh
volumes for this naming change. Confirm the provider health and the Hand's
worker connections before retiring the old container.

The disabled radare2 Hand uses `RADARE2_PROVIDER_URL` and
`RADARE2_PROVIDER_TOKEN` (formerly `RADARE2_ENGINE_*`), with default provider
host `radare2-provider`. Update the separate provider's network alias and its
credential configuration before enabling that Hand. Serena's Hand-internal
`provider` module and `--check-provider` command are renamed, but the upstream
Serena protocol socket `.engine.sock` is intentionally unchanged until the
independent provider repository migrates that wire contract.
