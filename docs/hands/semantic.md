# Serena Hand — optional semantic navigation

**Catalog:** `serena`. **Source:** [Serena README](../../services/hands/serena/README.md).

This is an **optional** independently deployed native Rust code-navigation/refactoring Hand.
The Python runtime and language-server children belong exclusively to the external
[`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp) fork,
which builds a separate private, multi-project provider container. The Rust Hand
owns the public MCP, registry and policy; the upstream-derived private manager
owns independent per-project stdio sessions and writable project state. The
private Unix socket uses the existing Serena state volume and same-UID peer
verification. **No Python source, Python dependencies, `engines/` tree or
Briareus-owned Engine deployment exists in V1.** The external runtime remains
necessary for this Hand; it is not an additional Briareus service. The accepted
private Unix transport replaces the older HTTP/TLS proposal in #589. Fork
deployment and recovery are documented by its
[provider owner](https://github.com/KobaProduction/serena-mcp/blob/main/ops/serena/README.md).

**Operational policy:** Serena is available for authorized project work. For Briareus source-code refactoring and dependency removal, Serena is **mandatory for agents** under the [project instructions](../../AGENTS.md#serena-semantic-code-analysis--mandatory-for-refactoring). Register and activate the actual linked worktree, then use symbol and reference analysis before edits. Project sessions start on demand; an idle stopped process is not evidence that the Serena Hand is down. No new container or global service restart is needed to start a project session. If the Hand or language server is unavailable, report the limitation explicitly rather than silently bypassing the required analysis.

A Serena `project_id` and registration do not justify a separate Git clone. Reuse the canonical repository and, when necessary, its Git-linked worktrees. Follow [workspace policy](../operations/git-and-worktrees.md). Language-server toolchains are operator-controlled, not automatically installed into new project clones.
