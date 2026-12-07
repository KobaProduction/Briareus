# Serena Hand — optional semantic navigation

**Catalog:** `serena`. **Source:** [Serena README](../../services/hands/serena/README.md).

This is an **optional** independently deployed native Rust code-navigation/refactoring Hand. The pinned upstream Serena distribution and language-server children run in a separate [Serena Engine](../../engines/serena/README.md) application. The Rust Hand owns the public MCP, registry and policy; the Engine owns native stdio sessions and writable project state. The private Unix socket uses the existing Serena state volume and same-UID peer verification. No Python dependencies are built into the Hand, and the Engine has no public MCP identity. Its own toolchain and provisioning contract are documented by its owner.

**Operational policy:** Serena is available for authorized project work. For Briareus source-code refactoring and dependency removal, Serena is **mandatory for agents** under the [project instructions](../../AGENTS.md#serena-semantic-code-analysis--mandatory-for-refactoring). Register and activate the actual linked worktree, then use symbol and reference analysis before edits. Project sessions start on demand; an idle stopped process is not evidence that the Serena Hand is down. No new container or global service restart is needed to start a project session. If the Hand or language server is unavailable, report the limitation explicitly rather than silently bypassing the required analysis.

A Serena `project_id` and registration do not justify a separate Git clone. Reuse the canonical repository and, when necessary, its Git-linked worktrees. Follow [workspace policy](../operations/git-and-worktrees.md). Language-server toolchains are operator-controlled, not automatically installed into new project clones.
