# V1 component responsibilities

This is a documentation view, not a deployment registry. Deployable resources are discovered from their [service-owned Compose directories](https://github.com/KobaProduction/Briareus/blob/v1/services).

| Component | Responsibility | Documentation |
| --- | --- | --- |
| Control Panel UI | Browser SPA, OIDC client state and operator experience | [Service](../services/control-panel.md) |
| Control Panel API | Accounts, encrypted credentials, PostgreSQL/SQLx and administration | [Service](../services/control-panel.md) |
| Gateway | Public bearer/MCP routing and OAuth resource metadata | [Service](../services/gateway.md) |
| Dependencies | PostgreSQL, Valkey, persistent Chromium | [Service](../services/dependencies.md) |
| Server | File access, command execution and durable jobs | [Hand](../hands/server.md) |
| Playwright | Internal Chromium and external browser mode | [Hand](../hands/browser.md) |
| GitHub and GitLab | Source control with provider-scoped accounts | [Hand](../hands/source-control.md) |
| Analyzer-R, Analyzer-G, radare2, Ghidra | Separate program-analysis providers and adapters | [Hands](../hands/analysis.md) |
| SigNoz, Grafana and Coolify | Read-only SigNoz, Grafana editing (runtime policy pending) and scoped Coolify observation/operations | [Hands](../hands/telemetry.md) |
| Skills Manager | Approved, version-pinned skill discovery and reading; administration in Control Panel API | [Hand](../hands/skills.md) |
| Serena | Optional semantic tooling; not currently running | [Hand](../hands/semantic.md) |

The catalog contains **17 resources** (4 core + 13 Hands). This total is **not** a promise that all possible resources or external dependencies are deployed.

Shared libraries are not independent runtime resources; consumers import their focused packages. External OIDC and native Ghidra projects remain under separate ownership.
