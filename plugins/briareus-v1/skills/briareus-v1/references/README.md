# Briareus V1

Briareus V1 is a **multi-service MCP platform**: one Gateway and Control Panel, independent MCP Hands, and stable PostgreSQL/Valkey/Chromium dependencies. Human authentication uses an external OpenID Connect provider; Briareus does not run a local user identity issuer.

**V1, on branch `v1`, is the only actively developed version.** V2 is a retired experimental prototype. Its former branch was removed after the complete source history was preserved in the annotated Git tag [`archive/v2-final-2026-12-14`](https://github.com/KobaProduction/Briareus/tree/archive/v2-final-2026-12-14). Only selected concepts from its documentation may be considered as optional future directions for V1; see [product direction](docs/core/product-direction.md). Do not port V2 Python source, Rauthy integration or its runtime architecture.

## Documentation by owner

| Start here | What it describes |
| --- | --- |
| [Agent instructions](AGENTS.md) | Required reading/routing and safe source changes |
| [Documentation index](docs/README.md) | All current owner domains |
| [Core architecture](docs/core/README.md) | V1 boundaries, security and service ownership |
| [V1 architecture principles](docs/core/architecture-principles.md) | Clean Architecture/DDD adapted to the current Rust and TypeScript codebase |
| [Optional future directions](docs/core/product-direction.md) | Selected V2 ideas retained for possible future consideration, not an implementation roadmap |
| [Core services](docs/services/README.md) | Gateway, Control Panel UI/API and Dependencies |
| [MCP Hands](docs/hands/README.md) | Server, Playwright, GitHub/GitLab, analyzers, SigNoz/Grafana/Coolify, Serena, Skills Manager |
| [Connect MCPs](docs/mcp-connections.md) | All provider names, English descriptions, connection URLs, OAuth and upload-ready PNG logos |
| [Operations](docs/operations/README.md) | Coolify, configuration, persistence, tests and Git/worktrees |
| [Architecture decisions](docs/decisions/README.md) | Current accepted architectural decisions |

## What exists in V1

The [service directories](https://github.com/KobaProduction/Briareus/blob/v1/services) define independently deployable core services and **optional MCP Hands**. Their source-owned Compose files determine the available catalog; not every Hand or upstream prerequisite is installed on every node, and source presence does not confirm live availability. There is **no Briareus-owned `engines/` layer or deployable Engine service**. Native upstream runtimes for Serena, Java Ghidra and radare2 are maintained and deployed outside this repository; they are prerequisites for their respective Hands, **not additional Briareus catalog entries**. See [ADR 0005](docs/decisions/0005-external-native-providers.md).

- **Control Panel UI** — web frontend at `/admin/*`.
- **Control Panel API** — node administration, encrypted account credentials, persistence and realtime at `/api/*`.
- **Gateway** — public HTTPS bearer authorization, protected-resource metadata and independent MCP routes.
- **Dependencies** — private PostgreSQL, Valkey and persistent Chromium.
- **Hands** — separately deployed file/terminal/jobs, Playwright, provider source control, program analysis, SigNoz/Grafana observation and authorized Coolify operations and optional semantic tools.

There is **no independent Management container, local OAuth issuer, legacy root MCP Bridge, separate Files/Terminal/Curl MCP, or aggregate Web/Observability MCP**. System `curl` can still be used as a Server terminal command. Serena is an optional semantic code-navigation and refactoring Hand; verify its live availability through the [owner contract](docs/hands/semantic.md). Its upstream runtime is built and tested separately in
[`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp),
not in this repository.

The accepted [runtime independence contract](docs/core/runtime.md#runtime-independence-from-control-panel) was verified in the agreed #594 scope: both Control Panel applications were stopped on Tambov while Gateway and configured Hands continued serving selected MCP operations. Physical host cold-start and extended-outage/revocation scenarios were outside that acceptance scope.

## MCP connections

Configure each Hand independently with its public Streamable HTTP endpoint and
OAuth. The canonical [connection catalog](docs/mcp-connections.md) contains
copy-ready names, descriptions, complete Tambov URLs and PNG logos for the
catalogued Hands. Use Control Panel's Connections page to confirm live availability.
**Briareus V1 / Skills Manager** — Discover and read approved agent workflows,
mandatory policies, and versioned supporting files.

- MCP Server URL (Tambov): `https://briareus.tmb.koba.nexus/knowledge/skills-manager/mcp`
- Authentication: OAuth
- Logo: [PNG for ChatGPT](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/skills-manager.png) · [SVG](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/skills-manager.svg)
- [Skills Manager owner contract](docs/hands/skills.md)

The Skills Manager URL is source-defined; deployment and authenticated
consumer acceptance are separate from the source catalog.

## Source layout

```text
services/
  control-panel/{ui,api}/       # separately deployed Control Panel applications
  gateway/                 # native public routing and bearer resource boundary
  dependencies/                 # PostgreSQL / Valkey / Chromium
  hands/                        # independently built optional MCP services
shared/                         # focused consumer-imported capabilities
deploy/templates/               # shared MCP Compose inputs
docs/{core,services,hands,operations,decisions}/
tests/                           # cross-owner contracts and fixtures
```

Services own manifests/locks/build inputs; shared packages serve explicit consumers. Each application is defined by its own directory and Compose entrypoint; Coolify watches only that directory; changing a Hand does not imply restarting Dependencies. See [repository map](docs/repository-map.md) and [deployment](docs/operations/deployment.md).

## Identity, data and validation

Gateway alone verifies external OIDC tokens (JWT locally by default, explicit introspection mode available), owns browser Code + PKCE sessions and node-role provisioning. API delegates identity verification to Gateway; UI has no provider SDK. The required node role is `BRIAREUS_NODE_ID`. Control Panel persistence defaults to **PostgreSQL/SQLx**, with SQLite supported only when explicitly selected for local/testing. Shared workspace files belong to the Server data plane; Ghidra native projects remain isolated.

Start with [OIDC configuration](docs/oidc.md), [MCP OAuth](docs/oauth-chatgpt.md), [database/recovery](docs/operations/database-and-recovery.md) and [validation](docs/operations/testing.md). Source state, CI, Coolify saved configuration and authenticated consumer acceptance are separate evidence.
