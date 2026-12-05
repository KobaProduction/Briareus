# Briareus V1 Server

One service, one `/infrastructure/server/mcp` surface and one native `briareus-server`
binary. Internal Rust modules provide file operations, workspaces, shell
execution and persistent jobs. The canonical service catalog places the public
route in the infrastructure group. The private endpoint remains `/mcp`, and
the service ID remains `server`. Files and Terminal are not independent
deployments or MCP surfaces.

`SERVER_MOUNT_PATH` (default `/workspace`) is shared with GitHub/GitLab checkout,
Web/browser downloads, API file administration and Analysis. The canonical Git
checkout is `projects/<repository-name>`; agents must reuse that directory and
create linked worktrees inside its ignored `.worktrees/` for parallel development.
A Server workspace ID identifies a command/job context, not a required nested
`projects/<id>/repo` clone. Follow
[the V1 Git/worktree policy](../../../docs/operations/git-and-worktrees.md).
The current workspace API accepts arbitrary valid workspace IDs and does not
enforce Git-repository naming; the checkout provider needs its own path guard.
Shell commands run as UID1000 in the container, not in a project chroot.

The file API uses a pinned workspace directory capability for filesystem
operations. Temporary attachments and staged copies retain directory
descriptors across validation and use atomic no-clobber publication or
replacement. Recursive copies reject nested symlinks; this deliberately
closes the old recursive-copy escape path. Terminal commands are still
ordinary authorized shell commands, not a filesystem sandbox.

Terminal policy reads use the existing shared Valkey key and Control Panel
fallback; the Panel remains responsible for policy writes and TTL. Audit
uses bounded allowlisted metadata; command, stdin, file contents and signed
attachment URLs are not copied into audit records.

Finished browser files are in `browser/downloads`. Use file operations or shell
commands to move/process them. The curl and git command-line utilities are installed by the service-owned
`system-packages.txt`; no curl MCP feature exists in Web.

The service runs with Docker `init: true`, so orphaned exited child
processes are reaped, and keeps the configured `SERVER_MEMORY_LIMIT`
(3 GiB by default). Terminal commands and jobs run in separate process
groups. The manager sends TERM/KILL to each owned process group on shell exit,
cancellation or timeout, including when the shell leader has exited but a child
ignores TERM. Completed job metadata is preserved. Docker's init process reaps
adopted zombies promptly; it is not a timer-based SIGKILL, because zombies have
already exited and cannot be killed. Processes belonging to a live non-reaping
parent need that parent to call wait(). Do not kill unrelated sessions or active
jobs after an arbitrary 300 seconds.

Automatic retention cleanup runs during the Server app lifespan. By default
it scans on startup and every hour and removes only finished job records and
logs older than seven days, up to 1000 per pass. It **never** deletes workspace
directories or running/cancelling jobs. Operators can set
`TERMINAL_AUTO_CLEANUP_ENABLED`, `TERMINAL_CLEANUP_INTERVAL_SECONDS`,
`TERMINAL_JOB_RETENTION_HOURS` and `TERMINAL_CLEANUP_BATCH_SIZE`. The
manual `job_cleanup` tool remains available for previews and exact control.

The Dockerfile builds the Rust runtime from its owned Cargo lock. Python and
uv remain available as project toolchain utilities, not as the MCP runtime.
Durable job metadata and private terminal configuration live in `.state/server`
inside the same physical workspace volume as the projects. The mount at
`/home/agent` preserves existing absolute paths; it is not a second project
root. Reproducible terminal caches use the separate protected subpath
`caches/server/data`, mounted at `/var/cache/briareus`. Both protected parent
directories are root-owned mode `0700`; the mounted leaf directories are
UID/GID 1000 mode `0700`. Provision both before starting Server, and migrate
existing terminal state with writers stopped. Follow the [storage and recovery
procedure](../../../docs/operations/storage-and-browser.md); never start a
blank replacement over existing state.

`TERMINAL_CACHE_ROOT` (set to `/var/cache/briareus` in the Compose entrypoints)
configures terminal defaults for `UV_CACHE_DIR`, `PIP_CACHE_DIR`,
`BUN_INSTALL_CACHE_DIR`, `npm_config_cache`, `GOCACHE`, `GOMODCACHE` and
`PLATFORMIO_CACHE_DIR`. Without that setting, existing tool defaults apply.
Explicit per-command environment overrides take precedence. These caches are
private to Server, because package caches may contain nonpublic dependencies;
other authorized Hands still share the normal workspace and common toolchains.
Do not redirect all of `HOME`, `XDG_CONFIG_HOME`, `CARGO_HOME` or
`GRADLE_USER_HOME` to a public cache path. Project-local environments remain
project-owned. If the managed `toolchains/platformio/packages` or `platforms`
directory exists under the workspace root, terminal defaults select it via
`PLATFORMIO_PACKAGES_DIR` or `PLATFORMIO_PLATFORMS_DIR`, respectively.
Existing absolute-path consumers must be migrated before removing any
compatibility aliases. No new standalone workspace or agent checkout is needed.

## Private Git execution

The native GitHub and GitLab Hands use the internal
`POST /internal/git/push` endpoint when deployed in private mode. This is not
a public MCP tool or a generic shell proxy. It uses the existing node service
token, typed push parameters and the same native process-runtime toolchain, process
groups, limits and caches as ordinary Server commands. Before execution it
rechecks the workspace path, selected local account/repository binding, remote
URLs, HEAD and hook digests. It returns only a fixed nonsecret result category
and verifies the requested remote ref after Git reports success. The provider
Hand remains the owner of account resolution, credential refresh and branch
policy. The endpoint does not receive provider credentials.

Server is optional: compatible Git Hands select their executor before any
mutating request and continue to support native Git on nodes without Server.
The default auto selection prefers an available compatible Server; operators
can choose native or server explicitly via GIT_PUSH_EXECUTOR in the provider
Hand. A failed or ambiguous delegated POST must not trigger a fallback push
in a different runtime. See
[shared Git transport](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md#local-git-transport).

## MCP workflow guidance

The Server Hand embeds `skills/server-project-workflow/SKILL.md` within its
source package. It publishes that file as an MCP `skill://` resource, the
experimental `io.modelcontextprotocol/skills` extension, a
`project_workflow` MCP prompt and the `read_project_workflow` read-only tool.
This gives tool-only clients an explicit way to retrieve the same guidance.

The workflow checks existing canonical Git checkouts before invoking
`workspace_create` or terminal commands. It is **agent guidance**, not an
enforcement policy: the current terminal can still run arbitrary authorized
shell commands.

The Hand advertises `git-<12 hex characters>` in its MCP server version when
Coolify passes `SOURCE_COMMIT` to the container. Outside such deployments, it
uses a deterministic `src-<hash>` of the packaged Hand source and skill files.
The Cargo package version is independent of the MCP revision.
