# MCP Hands — V1 capabilities

Each Hand is an **independently packaged, optionally deployed MCP application** under `services/hands/`. All Hands share the node's Gateway, externally verified user authority and typed discovery. The [runtime independence contract](../core/runtime.md#mandatory-runtime-independence--operator-decision-2026-12-07) requires every Hand to operate without Control Panel UI/API; existing private panel account resolution, policy and audit paths are migration debt under #594. Each Hand has its own build/Compose/lock and owner-focused tests.

**Current catalog: 14 Hands**, grouped by responsibility:

| Family | Catalog entries | Focused documentation |
| --- | --- | --- |
| Files, terminal, jobs | `server` | [Server](server.md) |
| Browser | `playwright` | [Browser](browser.md) |
| Virtualization and emulation | `appium` | [Appium](../../services/hands/appium/README.md) |
| Source control | `github`, `gitlab` | [Source control](source-control.md) |
| Program analysis | `analysis-r` (Analyzer-R), `analysis-g`, `ghidra`, `radare2` | [Analysis](analysis.md) |
| Observability and controlled infrastructure | `signoz`, `grafana`, `coolify` | [Telemetry & infrastructure](telemetry.md) |
| Knowledge and agent context | `skills-manager` | [Skills Manager](skills.md) |
| Semantic code tools | `serena` | [Serena](semantic.md) |

## Virtualization and emulation family

The `virtualization` transport namespace groups independently owned services
for Android emulators, iOS simulators, virtual machines, and isolated,
resource-intensive build, test and validation environments. **Appium is the
first implemented Hand in this family** and owns only approved Android/iOS
WebDriver sessions. It does not expose hypervisor lifecycle, general VM
provisioning or build workers. Those capabilities require distinct owner
contracts and deployments before being advertised as available. This
category is a navigation and routing family, not a shared privileged engine.

## Public tool contracts

Tool authorization and prompts remain **Hand-specific**. A reusable
[`Deny / Ask / Allow` tool policy kernel](https://github.com/KobaProduction/Briareus/blob/v1/shared/tool-permissions/README.md)
is available in `shared` for owners to adopt; it does not switch on prompts
for other Hands. In particular,
Grafana's opt-in inline write proposal is documented under the
[Grafana owner](../../services/hands/observability/grafana/README.md);
it does not enable or require inline approvals for any other Hand.

Follow the [canonical MCP catalog contract](tool-catalog.md) for semantic deduplication, explicit target selection and managed capability exposure.

## Knowledge family

The independent `knowledge` category is not limited to software development.
Skills Manager is its first implemented Hand; do not advertise planned
services as connected or allocate public MCP identities before implementation.

The intended functional boundaries for future design are:

- **Skills:** versioned, explicitly approved instructions, references and
  workflow policies, discoverable and readable by agents.
- **Documentation:** authoritative documents and repository references with
  source attribution, versioning, permissions and full-content access.
- **Knowledge and retrieval:** indexed source material, metadata filters,
  lexical and semantic search (a vector index is a possible derived store,
  not the authoritative document or approval record). Preserve exact source
  references and support reindexing after changes.
- **Work context:** scoped decisions, task state, outcomes and resumable work.
  Store or reference relevant actions and evidence; do not duplicate or
  replace the authoritative MCP invocation audit, Git history or Server job
  records.

These responsibilities may become independently owned services after their
contracts and access scopes are designed. They share a navigation family,
not an implicit trust boundary or a required monolithic database. Imported
documents, retrieved context and agent-generated notes remain distinguishable
from operator-approved instructions. Retrieval does not grant tool permissions.
Knowledge administration uses Control Panel API as a client of the owning
service. Skills Manager owns its registry and private management API; neither
MCP reads nor registry persistence requires a running Control Panel. See the
[registry migration procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover)
before replacing the transitional Control Panel-owned deployment.

## Briareus MCP-specific failure prevention

Before high-risk MCP operations (checkout, publish/merge, OAuth reconnect,
browser mutation, privileged Coolify calls) read the relevant preventive
checks from [MCP failure diagnosis](troubleshooting/README.md).
On failure or uncertainty, select only the matching guide. Each links
to the single owner and grounded incidents. These are
**Briareus-specific** lessons, not copies of general terminal/Git practices.
AI Agent Workflow remains a completely independent universal Skill library.

Service-owned Compose entrypoints define **possible deployments**, not their real-time health. Verify live availability before selecting a Hand; use [Serena](semantic.md) for semantic code navigation and refactoring when appropriate. Analyzer-G and Analyzer-R are separate Hands, not one legacy Analysis stack.

The [service directories](https://github.com/KobaProduction/Briareus/blob/v1/services/hands) own their Compose entrypoints, builds and directory-only watches. The public MCP connection instructions are [here](../mcp-connections.md); internal Hand `/mcp` endpoints must not be confused with Gateway's public path. Do not introduce independent Files, Terminal, Curl, root MCP bridge, aggregate Web/Observability or DevTools MCP services.
