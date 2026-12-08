# Repository and documentation ownership — V1

## Code

| Path | Responsibility |
| --- | --- |
| `services/control-panel/ui` | Static Vue SPA; its own Compose, build context, UI tests |
| `services/control-panel/api` | API, encrypted provider accounts, PostgreSQL/SQLite adapters and native schema migration |
| `services/gateway` | Public routing, token verification, MCP/resource metadata |
| `services/dependencies` | Third-party PostgreSQL, Valkey, Chromium and their lifecycle |
| `services/hands/<owner>` | Independently built/deployed MCP Hands (see source catalog) |
| `shared/<capability>` | Narrow reused contracts/policies/transports with explicit consumers |
| `services/**/docker-compose.yaml` | Independent deployment entrypoints; service directory defines its Watch Path |
| `deploy/templates` | Shared MCP Compose inputs |
| `tests/` | Cross-owner contracts, fixture code and validation |
| `scripts/` | Directory discovery, build validation, local launcher and quality checks |

There is no standalone Management source owner, independent Curl MCP, root `bridge` runtime, Briareus-owned `engines/` tree or central `common` application package. Gateway, Control Panel API and all MCP Hands are native Rust owners. Each builds from its own locked Cargo manifest and copies only required shared inputs. The UI has its own Bun lock; Briareus V1 has no Python sources or root Python development/quality dependencies. Independently maintained native provider runtimes use their own repository, dependency locks and lifecycle (see [ADR 0005](decisions/0005-external-native-providers.md)).

## Documentation

- `docs/core/`: system rules and runtime boundaries.
- `docs/services/`: Control Panel UI/API, Gateway, Dependencies.
- `docs/hands/`: one page per MCP Hand family, pointing to service-local READMEs.
- `docs/operations/`: deployment, persistence, validation and workspace practices.
- `docs/decisions/`: current decisions and explicitly superseded ADRs.

## Workspace policy

A repository under the Server's `/workspace/projects` has one canonical directory named after the repository (`briareus`). Parallel agents use linked Git worktrees in that checkout's ignored `.worktrees/`. A Server workspace ID is a command/job execution context, not an invitation to create duplicate clones. Read [the V1 Git/worktree policy](operations/git-and-worktrees.md) before any workspace creation or checkout; the current tools do not enforce its naming convention.

Coolify Watch Paths contain only the owning service directory. CI derives shared build dependencies from actual imports and Cargo manifests; shared changes require explicit consumer deployments, not blanket shared or repository-wide watches. Actual saved Coolify Watch Paths must be checked separately.
