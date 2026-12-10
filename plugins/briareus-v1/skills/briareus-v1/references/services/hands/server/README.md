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

Terminal admission and job execution policy are owned by the Server in
`server_hand.terminal_policy` on the existing node PostgreSQL. Before replacing
the deployed Server, apply `migrations/0001_owner_terminal_policy.sql` against
the same node database; the script copies the current Panel policy once,
checks equality and leaves its legacy row intact. Production startup fails
closed if the owner policy or PostgreSQL is unavailable. Each authorized
terminal/job action reads the current durable policy; a failed policy lookup
must never fall back to permissive defaults or an expired Valkey cache.
Control Panel can edit this policy through the existing private Server listener
at `/internal/server/terminal-policy`, using `BRIAREUS_SERVICE_TOKEN`, exact
private Host admission and revision-checked writes. It is not a runtime
dependency. The Server code and isolated contracts have no Panel terminal-policy HTTP
reader, no terminal-policy Valkey cache fallback and no retired Panel audit
publisher. The owner-local PostgreSQL policy is authoritative. Audit uses bounded allowlisted metadata; command,
stdin, file contents and signed attachment URLs are not copied into records.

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

When the reaped command's process group has already disappeared, completion
does not wait for a cleanup timer. A surviving group retains its bounded
TERM grace followed by KILL. Job waiters subscribe to completion, and log
readers subscribe to newly retained bytes or completion. The native runtime
uses versioned per-job notifications and absolute request deadlines, not
periodic status or log-file polling. Cancelling an observer never cancels
the persistent job; retained metadata and output cursors remain authoritative.

Process creation, registry snapshots and durable metadata updates use the
blocking worker pool; log writes and flushes use asynchronous file I/O.
Log readers open a consistent snapshot under the registry lock and read
the bytes outside it. A stopped or failed drain marks the log truncated
and joins the writer before publishing the terminal record and EOF. The
ordinary exec stdout/stderr drain shares one deadline. Storage failures
may delay or prevent durable completion; they do not justify polling or
publishing unwritten bytes.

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
root. Reproducible terminal caches use the protected subpath
`caches/server/data` reached through the workspace mount, not a second
physical copy. The `/var/cache/briareus` submount remains an absolute-path
compatibility alias. Server alone has supplementary group 41001 for
traversal of the root-owned cache parent (0710); the data leaf remains
UID/GID 1000 mode 0700. Other Hands must not receive this group. Private home
state remains under the root-owned mode-0700 parent. The Server entrypoint
validates the old/new cache layout and both mount identities before dropping
privileges. Follow the [storage and recovery procedure](../../../docs/operations/storage-and-browser.md).

### Managed toolchains and cache lifecycle

Ordinary commands remain the interface: `cargo build`, `bun install`,
`uv sync`, etc. The image-owned native decorator is installed ahead of the
selected terminal PATH under the original tool names, only when their original
executables are present. The existing shared toolchain installation is not
rewritten. The decorator execs the native executable with the original argv,
preserving output, exit status, stdin, signals and process-group ownership.
Help/version and unrelated operations pass through without decoration noise.
A managed operation may emit a short stderr diagnostic; stdout remains native.

`TERMINAL_CACHE_ROOT` selects the canonical cache path in Compose.
Server supplies `UV_CACHE_DIR`, `PIP_CACHE_DIR`, `BUN_INSTALL_CACHE_DIR`,
`npm_config_cache`, `GOCACHE`, `GOMODCACHE`, `CCACHE_DIR`, `SCCACHE_DIR`
and `PLATFORMIO_CACHE_DIR`. Existing per-command environment and native
CLI overrides remain available. Bun/uv can now hardlink compatible package
files into ordinary project-local node_modules/.venv; do not combine all
installed environments. Use native copy mode for dependencies that mutate
installed files or do not share the same trust domain. npm's download cache
does not by itself deduplicate installed files. Caches are not credentials
stores; do not relocate whole HOME, Cargo credentials or Gradle configuration.

For Cargo versions exposing `build_directory` in native metadata, supported
build/test/check/run/doc/clippy/metadata/clean commands with default paths
use `CARGO_BUILD_BUILD_DIR=<cache>/builds/cargo/{workspace-path-hash}`.
The native target directory and final artifacts stay at their ordinary
project path. Workspace roots remain isolated across checkouts/worktrees.
Explicit target/build directories, Cargo config files, unsupported versions
or ambiguous invocation options do not receive managed Cargo build-dir routing.
For supported project Cargo build/test/check/run/doc/bench/clippy/rustc commands,
explicit `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`, an unmanaged
`CARGO_BUILD_BUILD_DIR`, `--target-dir`, `--build-dir`, `--config`,
unstable CLI options or Cargo configuration trigger a **one-command warning
and confirmation handshake** rather than silently bypassing SSD intermediates.
The first invocation exits nonzero *before* native Cargo runs, explaining
why the cache is bypassed and how to inspect/prune the SSD cache. When a
nonstandard build route is genuinely needed, repeat the *same* command with
the Server-only `--server-cache-confirm` flag before the Cargo verb, e.g.
`cargo --server-cache-confirm build --target-dir /custom`. The decorator
prints the warning again, removes only that flag and launches native Cargo.
Confirmation applies to **that invocation only**; a later build prompts again.
An unavailable managed SSD cache uses the same warning/confirm flow.
The acknowledgement is agent-supplied and is **not authenticated owner
approval**; an operator-approval workflow, if required, is a separate
authorization control. No global silent opt-out is introduced.
The ordinary project-local `target` remains unchanged. Metadata/help and
cleanup operations remain usable for diagnostics and recovery. This guard
covers decorated Cargo invocations under Server project paths, not arbitrary
absolute-path binaries or a privileged host process.
Cargo's existing registry and rustup toolchain are reused. The decorator
obtains the resolved native build directory from Cargo metadata and records
its canonical workspace owner and last-use timestamp under the private
cache `.owners/cargo` directory. A conflicting or malformed ownership
record is rejected instead of silently reassigning the cache to another
project. Read-only metadata queries do not create an owner record.
For operator diagnostics, the internal executable
`briareus-toolchain cache-status` returns JSON with managed Cargo roots,
allocated bytes, owner state and advisory lease evidence. It does not delete
data. Ordinary build commands do not require a separate CLI.

The Server-owned build-cache retention pass runs at startup and once per
configured interval. V1 Compose enables it; a standalone binary defaults
to disabled. Only registered intermediate directories whose canonical
workspace no longer exists and whose owner record and entire tree have
been inactive for at least 24 hours are eligible. Existing projects,
unregistered legacy roots, shared package stores, ordinary target/release
outputs, installed toolchains and other persisted data are never swept.
Each removal requires the exclusive Server lease, existing native
`.cargo-lock` locks, Cargo cache marker, verified directory identity and
visible same-UID process reference checks (cwd/exe/root/fds/maps).
Pinned Linux directory descriptors and openat2 prevent traversal through
symlinks or nested mounts. Incomplete evidence blocks deletion. The tree
is atomically isolated under a unique `.evicting-*` name; a failed check
before deletion restores its original name without replacing a newly
created root. An interrupted or partially deleted quarantine is reported
for operator review, not automatically resumed. Do not remove the tiny
lease records: their inode identity is shared with native launchers.
These guards cover the Server process namespace and participating native
operations, not privileged host processes or an adversarial shell sandbox.

Settings (V1 Compose defaults):

- `TERMINAL_BUILD_CACHE_AUTO_CLEANUP_ENABLED=true`
- `TERMINAL_BUILD_CACHE_CLEANUP_INTERVAL_SECONDS=3600`
- `TERMINAL_BUILD_CACHE_RETENTION_HOURS=24` (minimum 24)
- `TERMINAL_BUILD_CACHE_CLEANUP_BATCH_SIZE=8` (maximum 64 per pass)
- `TERMINAL_BUILD_CACHE_SOFT_FREE_GIB=40` (advisory; zero disables warning)

The soft budget warns on managed Cargo builds and maintenance passes but
does not block a build or authorize deletion of younger/active/unknown
roots. Operators may run `briareus-toolchain cache-prune` for a dry-run
using the same policy and checks; `cache-prune --apply` explicitly applies
one bounded pass. Both return candidate status, allocated bytes,
free-space observations and recovery paths. Allocated directory bytes
may overlap through hardlinks, and concurrent filesystem activity affects
the before/after free-space observation. Neither number is a guaranteed
physical reclaim.

The panel's connected-Server Dashboard uses the same native safety model
through `build_cache_status` and `build_cache_prune` MCP operations.
The authenticated administrative API exposes inventory, a dry-run preview
and an explicitly confirmed mutation. Only an eligible orphan root is
removed. The cleanup's root fd may cross the one canonical SSD mount under
`/workspace/caches/server/data` (whose identity is verified); **all**
subsequent descendant opens still reject symlinks, magic links and mount
crossings via pinned `openat2` descriptors. This fixes an `EXDEV` error
when the protected cache volume is mounted as a separate filesystem.

The image includes SHA-256-pinned sccache 0.21.0. Default compatible managed
Cargo builds use a local-only compiler cache with a private Unix socket,
bounded native LRU store (`TERMINAL_SCCACHE_CACHE_SIZE_GIB=5`) and client-side
compilation. Only resolved intermediate and ordinary target paths are
normalized; source paths and path-sensitive environment dependencies remain
verbatim. Native incremental settings, Rust flags and explicit compiler
wrappers/configurations are preserved; incremental crates can bypass the
cache, and cache-server I/O failure falls back to native compilation.
Set `TERMINAL_SCCACHE_ENABLED=false` to opt out. Native `sccache --show-stats`
reports the managed store. No remote compiler-cache backend is selected.
Different worktrees keep independent mutable Cargo output trees.

Gradle Wrapper (`./gradlew`) and Maven Wrapper (`./mvnw`) are native,
project-owned launchers. Server defaults `GRADLE_USER_HOME` to the existing
private home and discovers the installed shared JDK 21; it adds an existing
Maven or standalone Gradle installation to PATH only as a fallback. No
Gradle version is selected in place of a project's pinned wrapper. Startup
relocates only native Gradle `caches`, wrapper `dists`, and Maven
`repository` into `<cache>/gradle/{caches,distributions}` and
`<cache>/maven/repository`, retaining native paths as symlinks. Existing
directories move by same-mount rename, not copy; conflicting/custom paths
are left intact. Gradle properties, init scripts, daemon state, credentials
and Maven settings remain in the private home. The Maven repository may
contain unpublished locally installed artifacts and is not generally
disposable. Native dependency and wrapper-distribution reuse is automatic.
Task-output caching follows Gradle's own project properties and command
line: do not globally force `org.gradle.caching=true` over a project's
explicit false, or enable experimental configuration caching. Projects that
enable the native build cache share its results; `--no-build-cache` wins.
Native JVM cache locks remain authoritative, including wrapper/daemon
processes that bypass PATH. No generic JVM cache-prune is enabled.

Android builds use the same Gradle mechanism. Server supplies
`ANDROID_HOME` only for an existing shared SDK layout
(`toolchains/android-sdk` or `toolchains/android`) and preserves explicit
`ANDROID_HOME`/`ANDROID_SDK_ROOT` and project `local.properties`.
SDK, NDK, AGP and JDK versions remain project/toolchain-owned; cache support
does not install a missing SDK or prove APK assembly.

CMake/Ninja retain their native build directories, presets and generator
selection. If an executable ccache is on the terminal PATH, Server sets
the native first-configuration defaults `CMAKE_C_COMPILER_LAUNCHER` and
`CMAKE_CXX_COMPILER_LAUNCHER` to ccache. CMake's explicit launcher/cache
variables and per-command overrides (including empty disable) retain
precedence. Object cache entries are shared without merging incompatible
mutable CMake trees. Compiler invocations remain quiet and take shared
leases; ccache's own cleanup commands take exclusive leases. Wider embedded and Android build acceptance remains under #581.

Managed package operations hold a shared advisory file lease; recognized
native cache-clean operations require an exclusive lease. Managed Cargo
build/clean commands use a workspace-scoped lease. Locks survive native
exec and are released when the owning process exits. These leases guard
participating launchers, not arbitrary absolute-path invocations or shell
filesystem mutations. Automatic eviction is restricted to the registered Cargo orphan policy
above. Keep release artifacts separate from disposable scratch and retain
existing job-log retention semantics.

If the managed `toolchains/platformio/packages` or `platforms` directory
exists, terminal defaults select it via `PLATFORMIO_PACKAGES_DIR` or
`PLATFORMIO_PLATFORMS_DIR`, respectively. Existing absolute-path consumers
must be migrated before removing any compatibility aliases. No new
standalone workspace or agent checkout is needed.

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
