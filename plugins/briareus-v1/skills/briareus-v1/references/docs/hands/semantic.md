# Serena Hand — optional semantic navigation

**Catalog:** `serena`. **Source:** [Serena README](../../services/hands/serena/README.md).

This is an **optional** independently deployed native Rust code-navigation/refactoring Hand. The pinned upstream Serena distribution remains a stdio subprocess; the Briareus runtime does not depend on a Python MCP facade. It indexes authorized existing workspace folders and starts child language-server sessions subject to bounded process and memory limits. Its own toolchain and provisioning contract are documented by its owner.

**Operational policy:** Serena is available for authorized project work. Prefer semantic navigation and symbol-aware refactoring when appropriate; verify live MCP availability and use the registered canonical workspace or intended linked worktree. Idle project processes may stop automatically and start on the next call; this does not mean the Hand is stopped. Do not restart the service merely to start a project session.

A Serena `project_id` and registration do not justify a separate Git clone. Reuse the canonical repository and, when necessary, its Git-linked worktrees. Follow [workspace policy](../operations/git-and-worktrees.md). Language-server toolchains are operator-controlled, not automatically installed into new project clones.
