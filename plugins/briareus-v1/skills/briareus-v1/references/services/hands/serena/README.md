# Briareus V1 / Serena

Semantic code navigation and refactoring over Server workspace folders. Register project_id and folder through MCP or SERENA_PROJECTS; each project receives its own stdio process and private Serena state. Process count and idle closure are configurable. No per-project container or network port is created.

The Briareus Hand is native Rust and contains no Python, uv, upstream
Serena distribution or language-server installation. Its private Streamable
HTTP endpoint uses the shared MCP runtime, discovery, audit and telemetry.
Gateway retains the external OIDC boundary.

The independently built [`KobaProduction/serena-mcp`](https://github.com/KobaProduction/serena-mcp)
provider owns the upstream Python distribution and its multi-project stdio
children in a separate private container. There is no Briareus-owned Engine application: the separate upstream provider
is a prerequisite of this Hand and retains its own runtime, state and release
lifecycle (see [ADR 0005](../../../docs/decisions/0005-external-native-providers.md)). The
Hand opens an authenticated-by-UID Unix socket in the existing private Serena
state volume. No TCP listener, extra public MCP identity, or new shared secret
is introduced. The Hand's workspace mount is read-only; the upstream provider
writes project files and private HOME directories. The Hand alone writes
the registry. Both keep the existing UID 1000 and internal paths.

Each registered project has a serialized stdio session with a bounded
300-second call deadline. A disconnected HTTP caller does not cause a possibly
committed edit to be replayed. A lost provider transport produces an explicit
unknown-outcome error. A new independent request can start a fresh session
only after the previous session's cleanup is confirmed. Stop and idle eviction
close the socket and wait for provider-owned process group termination.
A provider restart invalidates the cached catalog by its boot identity;
Hand health requires the external provider's health handshake.
The registry retains the existing `projects.json` format and state volume,
and project HOME directories retain their identities. Registration and
unregistration use atomic replacement of the registry; neither deletes
source files. The temporary catalog process has a separate private HOME.
The existing tool catalog and payloads are forwarded dynamically, with
`project_id` required on every upstream tool. Project activation, shell
execution and the other blocked upstream management tools are not exposed
and cannot be invoked by direct name.

## Native validation

```sh
cargo fmt --check --manifest-path services/hands/serena/Cargo.toml
cargo test --locked --manifest-path services/hands/serena/Cargo.toml
cargo clippy --locked --all-targets --features contract-fixture --manifest-path services/hands/serena/Cargo.toml -- -D warnings
cargo build --locked --manifest-path services/hands/serena/Cargo.toml
```

See [test fixtures](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/serena/tests/README.md) for native HTTP-to-stdio acceptance and
pinned upstream image checks. A synthetic fixture is not proof of real
language-server or deployment acceptance. Deployments retain the existing
UID 1000, workspace and Serena state volumes; do not run two owners against
one state volume.

By default, project session count is unlimited (`SERENA_MAX_PROCESSES=0`);
the operator can set a positive limit from 1 to 64 if needed. Each idle
session closes after five minutes (`SERENA_IDLE_SECONDS=300`). The sweep
runs every 15 seconds (`SERENA_REAP_INTERVAL_SECONDS=15`). An active tool
call is never evicted; when a positive process limit has been reached,
a new request will evict the least recently used idle session. Existing project registrations and code files persist.
Failures closing one project are logged and do not disable the next sweep.

The independently deployed Serena provider container runs with `init: true`
to reap orphaned descendants.
The external provider has its own deployed memory cgroup, independent of the
Rust Hand's `SERENA_HAND_MEMORY_LIMIT` (512 MiB Compose default). The old
`SERENA_MEMORY_LIMIT` entry may remain in an earlier Hand container environment,
but is not read by the native Hand; do not use it to configure the provider.
Configure the two resource limits independently, based on actual usage. Keep
`SERENA_MAX_PROCESSES` consistent on both applications for shared project
concurrency control. The provider is not rebuilt when the Hand changes.

Language runtimes belong to Server's shared `<SERVER_MOUNT_PATH>/toolchains`.
Each Serena child prepends `toolchains/bin` from that mount to its PATH, using
the same Node.js, Bun and Go entry points as Server. Install and update those
toolchains through Server; they are not bundled again. Python for upstream Serena remains exclusively in the provider's frozen
environment. Its source, Dockerfile, build recipe and CI are owned by the
[`serena-mcp` fork](https://github.com/KobaProduction/serena-mcp).

The Hand retains a read-only workspace view for canonical folder validation.
The external provider validates the same path again, owns the private HOME and
uses the operator-owned configuration below. It is a private utility, not
another public Hand.

A monorepo must select its languages and workspace folders in
`.serena/project.yml`; automatic initial setup may select only Python. For a
mixed Rust/Python repository, select `rust` and `python`. Keep the project
root and add the service Cargo workspace directories with tracked lockfiles
as `ls_workspace_folders`. Shared crates are resolved through Cargo path
dependencies; do not register unlocked shared libraries as independent
workspaces, because rust-analyzer may generate lockfiles and build targets.
This preserves cross-crate navigation without changing the product's Cargo
workspace layout. Exclude nested worktrees, local caches, Cargo targets and
node_modules from indexing. Restart only
that project's process after changing its language-server configuration.
Project state and language-server processes remain isolated by project_id.

## Operator-owned tools

Agents use runtime UID 1000. Only an operator's separate root terminal in the
Server container installs or updates shared tools. Do not expose a root shell
through MCP. The workspace root must be root-owned with a sticky bit, and the
toolchain tree must be root-owned and not writable by agents. The sticky bit
prevents agents from renaming the protected toolchain directory through its
otherwise writable parent; project directories remain writable.

Serena requires the operator's native `toolchains/serena/serena_config.yml`
before starting a project. It copies that configuration into each private
Serena home, where Serena can maintain its own project state. Native
`ls_base_cmd` settings point to installed language servers and bypass Serena's
automatic package installers. Missing provisioning returns an operator-action
error. `GOTOOLCHAIN=local` also prevents automatic Go toolchain downloads.

The following installation example uses the existing shared Node.js, Bun and
Go runtimes and authorizes only the existing WayLane project. Change the exact
project path when provisioning another project; do not trust a wildcard root.
Run this block in **Coolify → Server application → Terminal as root**, not in
an agent's MCP terminal. Bun installs the JavaScript language servers; npm is
not invoked. The version pins match the Serena version in this image.

```sh
set -eu
test "$(id -u)" -eq 0
server_mount="${SERVER_MOUNT_PATH:-/workspace}"
toolchain_dir="$server_mount/toolchains"
serena_project="$server_mount/projects/waylane/repository"
test -d "$serena_project"
export PATH="$toolchain_dir/bin:$PATH"
command -v node
command -v bun
command -v go
install -d -m 0755 "$toolchain_dir/serena" "$toolchain_dir/bin"
cd "$toolchain_dir/serena"
bun add --exact --ignore-scripts pyright@1.1.403 typescript@5.9.3 typescript-language-server@5.1.3
GOBIN="$toolchain_dir/bin" go install golang.org/x/tools/gopls@v0.24.0
cat > "$toolchain_dir/serena/serena_config.yml" <<EOF
projects: []
trusted_project_path_patterns:
  - "$serena_project"
ls_specific_settings:
  python:
    ls_base_cmd: ["$toolchain_dir/serena/node_modules/.bin/pyright-langserver", "--stdio"]
  typescript:
    ls_base_cmd: ["$toolchain_dir/serena/node_modules/.bin/typescript-language-server", "--stdio"]
  go:
    ls_base_cmd: ["$toolchain_dir/bin/gopls"]
EOF
chown root:root "$server_mount"
chmod 1777 "$server_mount"
chown -R root:root "$toolchain_dir"
chmod -R a+rX,go-w "$toolchain_dir"
```

### Native Rust language server

Use the existing pinned Server Rust toolchain, including the matching
`rust-analyzer` and `rust-src` components. Install a missing component from
the administrative Server terminal, for the already installed toolchain only.
Do not install a second Rust distribution through Serena. The native
`rust-analyzer` executable must be on the shared toolchain PATH; the standard
library sources must match the installed compiler.

Merge the following entry into the existing operator-owned
`ls_specific_settings` mapping (do not overwrite the other language settings
or expand the trusted-project list merely to enable Rust):

```yaml
ls_specific_settings:
  rust:
    ls_base_cmd: ["/workspace/toolchains/bin/rust-analyzer"]
```

Use the actual shared mount path if it differs from `/workspace`.
Preserve root ownership and agent read-only permissions. Project-level
language selection and workspace folders do not require enabling arbitrary
project activation commands.

After changing these tools or this configuration, stop only the affected Serena
project through `stop_project`; its next call starts a fresh process.
Verify a Rust document-symbol query and a cross-crate reference query, and
verify the previously configured languages still work. A transient LSP
`content modified` response during indexing is not a successful reference
query; repeat it after the workspace has loaded. New tool
requests go to the operator. Do not work around the protected directory by
changing its permissions or installing a second runtime in a project folder.

## Upstream outcome classification

Upstream MCP protocol rejections and deterministic tool preconditions (missing workspace files, unresolved or ambiguous edit targets, and memory policy/size violations) are recorded as caller rejections. Other upstream tool errors remain runtime failures; transport loss, interrupted operations and unconfirmed child cleanup remain infrastructure errors. Internal outcome metadata is removed before the result is returned to the caller.
