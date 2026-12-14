# Briareus V1 documentation

Use these **active, owner-specific entrypoints** instead of reading every Markdown file:

| Domain | Canonical documentation |
| --- | --- |
| Core runtime and architecture | [Core](core/README.md) |
| Control Panel UI, API, Gateway, Dependencies | [Services](services/README.md) |
| Independent MCP providers | [Hands](hands/README.md) |
| Deployment, tests, configuration, Git/worktrees | [Operations](operations/README.md) |
| Architecture decisions | [ADRs](decisions/README.md) |

Specialized references remain available where relevant: [repository map](repository-map.md), [external OIDC](oidc.md), [MCP OAuth](oauth-chatgpt.md), [MCP connection names/icons](mcp-connections.md), [GitHub history operations](github-history-surface.md), [GitHub Actions](github-actions.md), and [file-transfer contract](file-service.md).

The **service-owned Compose entrypoints**, not a handwritten deployment registry or Hand count, determine deployable resources. Read the owner service README for implementation details, [operations](operations/README.md) before changes to infrastructure, and [the root agent instructions](../AGENTS.md) before development.

**V2 is retired.** Its former branch was removed after the complete source history was preserved in the annotated Git tag [`archive/v2-final-2026-12-14`](https://github.com/KobaProduction/Briareus/tree/archive/v2-final-2026-12-14). Do not use its `AGENTS.md`, Python source, Rauthy assumptions or implementation workflow as V1 authority. Selected concepts are summarized as optional future directions in [V1 product direction](core/product-direction.md); they are not an approved roadmap.
