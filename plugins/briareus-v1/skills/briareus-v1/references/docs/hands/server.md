# Server Hand — files, terminal and jobs

**Catalog:** `server`. **Source:** [`services/hands/server`](../../services/hands/server/README.md). **Public MCP:** `/infrastructure/server/mcp`.

One service owns file operations, workspaces, shell commands, persistent asynchronous jobs and interactive PTYs. There is **no separate Files MCP or Terminal MCP**. Server owns execution limits in `server_hand.terminal_policy` on existing PostgreSQL; every admitted terminal/job request reads that owner state and fails closed if it is unavailable. Control Panel is an optional administrative client through the Server's private token-authenticated revisioned route. The source-owned one-time migration preserves the original Panel row. The Server
runtime and its disposable acceptance fixture contain no old Panel HTTP
terminal-policy reader or Valkey terminal-policy fallback. Git and other system utilities, including `curl`, may be invoked as terminal commands; none is a separate Curl MCP service.

## Shared filesystem

`SERVER_MOUNT_PATH` defaults to `/workspace`. Server, permitted GitHub/GitLab checkouts, Playwright downloads and API file administration use that shared volume; the Ghidra native project store remains isolated. File operations use bounded paths, atomic/validated uploads and guards against traversal and symlink escape. See [Files contract](../file-service.md).

## Build-cache exhaustion and owner approval

The canonical intermediate Cargo cache lives on the dedicated SSD
(`/workspace/caches/server/data`); ordinary project-local `target` and
release artifacts are retained until their owning worktree is safely retired.
**An exhausted cache SSD is not permission to silently redirect build
intermediates to the system NVMe.** For decorated Cargo builds, the first
explicit build-path override produces a warning and exits without compiling.
The warning explains SSD cleanup and the one-invocation opt-in:
`cargo --server-cache-confirm build …`. If the caller repeats with that
flag, the Server decorator prints an acknowledgement warning, strips the
Server-only flag and runs native Cargo. Ordinary project-local `target`
continues unchanged; safe cache cleanup is the recommended first response.
See the [Server implementation contract](../../services/hands/server/README.md#managed-toolchains-and-cache-lifecycle).
This is an **agent-controlled confirmation**, not verification of the human
owner's approval. Agents must still follow operator-approval requirements
when an exception calls for them. The decorator is not a shell sandbox.

Under `/workspace/projects`, create **one canonical repository folder per Git repository**, named after the repository (`briareus`, not `briareus-<task>`). Concurrent agents use `git worktree add` inside that repository's ignored `.worktrees/`. Terminal workspace IDs name Server's persistent command contexts; **they are not a mandate to create another Git clone or `projects/<id>/repo`**. Follow the [V1 Git/worktree policy](../operations/git-and-worktrees.md) before creating or reusing repository directories. Current Server workspace operations do not themselves guarantee canonical Git names.

## Process and retention model

Short operations use bounded exec; long-lived work uses jobs, optionally PTY-backed. Jobs have cursor-addressed output and explicit cancel/wait/delete. The Server image runs non-root (UID 1000) under Docker init, with configured memory budget. Process-group cleanup terminates owned children, not other sessions. Finished-job records/logs have bounded automatic retention (enabled by default) and manual `job_cleanup` preview; **workspace directories are not automatically deleted**. Operators must distinguish job-log cleanup from project/worktree cleanup.

See the [source README](../../services/hands/server/README.md) for settings and specifics, [tests](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/server/tests/README.md) for focused checks, and [deployment](../operations/deployment.md).
