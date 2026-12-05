# Persistence, browser lifecycle and external engines

## Shared volumes

Several resources use the same explicitly mounted **V1** persistent files; others own private volumes. The node's shared workspace, browser profile and browser-transfer storage have separate purposes:

- Workspace: canonical `projects/`, shared `toolchains/`, `caches/`, Playwright downloads and protected `.state/server` in one physical named volume. Server mounts the protected state at `/home/agent` and `caches/server/data` at `/var/cache/briareus`; neither is another project tree or independent volume.
- Browser profile: authenticated Chromium profile/settings; not a generic Files directory.
- Browser-transfer storage: transient data-plane transfer between browser and workspace owners.
- PostgreSQL and Valkey: Dependencies owner; PostgreSQL application state is durable, Valkey is a cache/lease service.
- Native Ghidra projects: **external** engine-owned data, not the Server filesystem.

Do not attach two independent node environments to the same writable physical data volume merely because their names match. New V1 installations require distinct, reviewed external volume names, node network and Destination. Preserve existing volume identities when changing an application's display name.

## Server storage provisioning and migration

Keep project source, project-local dependencies and artifacts under
`projects/<repository-name>`; use `toolchains/` for intentionally shared
installed runtimes and `caches/` for reproducible caches. Do not create
parallel project trees under `home`, `agents` or a nested `workspace`.
The Unix home path remains a compatibility interface inside Server, not a
project location. Keep private job metadata, local configuration and
credentials isolated from ordinary workspace-only consumers.

Before creating Server, provision the following paths in its existing
workspace volume (not in a new physical volume):

| Physical path in volume | Owner | Mode | Container path |
| --- | --- | --- | --- |
| `/` | root:root | `1777` | `/workspace` |
| `.state` | root:root | `0700` | protected parent |
| `.state/server` | 1000:1000 | `0700` | `/home/agent` |
| `caches` | root:root | `0755` | shared cache parent |
| `caches/server` | root:41001 | `0710` | Server-only traversal parent |
| `caches/server/data` | 1000:1000 | `0700` | canonical workspace path; `/var/cache/briareus` alias |

Docker Engine `volume.subpath` requires pre-existing real directories.
The root-owned parents preserve privacy. The cache parent is traversable
only by root and Server's dedicated supplementary group 41001; no other
workspace Hand receives it. An existing root:root mode-0700 cache parent
is accepted and converted by the Server entrypoint after checking the leaf,
mount inode identity and parent ownership. The private home parent is unchanged.
The local launcher provisions a fresh installation and refuses to bypass an
existing `home/agent` or separate terminal-home volume. Standalone/Coolify
operators provision the actual node's volume before deploying.

For an existing same-volume `home/agent`, validate the new Compose, exact
volume, ownership, consumers and absence of active Server jobs/execs. Stop
Server and other state writers, then rename the old subdirectory to
`.state/server` on that same filesystem, preserving its inode and metadata.
Remove only the now-empty `home` parent. Do not create an empty replacement
or a second copy of mutable state. For a separate legacy terminal-home
volume, copy with metadata and hardlinks while writers are stopped; compare
the copy and retain that volume until acceptance. Keep the prior image and
configuration available for rollback: with writers stopped, restore the old
subpath if the deployment must be reverted. Do not remove private state,
credentials or retained job records as part of cache cleanup.

Verify the persisted Coolify Compose has three mounts of the same workspace
volume: the root, `.state/server`, and `caches/server/data`. The latter
submount is a compatibility alias, not the managed package-cache path.
Use the workspace mount for both package store and installed dependencies:
Linux rejects hardlinks between separate bind mounts even on the same ext4
filesystem. Validate actual mount identity, owner/modes, effective groups,
real package hardlinks and authenticated terminal/job calls. Ordinary UID
1000 without group 41001 must still be denied access to protected cache
and home paths. Server Files API excludes private paths and recursive
operations on their protected ancestor; authorized shell commands are not
a filesystem sandbox. See the [Server owner](../../services/hands/server/README.md)
for decorator, cache and PlatformIO contracts.

The Server entrypoint also migrates the default private Gradle and Maven
cache leaves when the private home mount matches its expected inode.
Gradle `caches` and wrapper `dists`, plus Maven `repository`, are renamed
within the physical workspace mount and linked back at their original
native paths. This preserves existing contents and distribution paths.
Never run this migration while the old Server or another writer of these
leaves is active; a nonstandard symlink or conflicting destination is left
untouched, not merged or deleted. User-home configuration and credentials,
daemon state and installed JDKs are not moved. Maven's local repository
may include unpublished locally installed artifacts and must not be
treated as a disposable download cache.

## Browser resource ownership

Dependencies owns the running Chromium container, Xvfb/Supervisor and memory cgroup. Playwright owns CDP session/click/reconnect behavior and Browser Operator interaction. A Playwright redeploy does not imply Chromium restart. Changing a `CHROMIUM_MEMORY_LIMIT` deployment variable may require container recreation or a separate live cgroup update; verify the actual memory limit and `oom_kill` counter before claiming an effect.

A browser click blocked by an overlay is an actionable caller-state warning; a CDP/Chromium OOM or transport timeout is a real runtime failure. Use source [Playwright settings](../../services/hands/web/playwright/README.md) and [Chromium source](https://github.com/KobaProduction/Briareus/blob/v1/services/dependencies/chromium/README.md).

## Data recovery

Do not delete the browser profile, workspace, production database or encrypted account keys during Git cleanup or an unrelated Hand update. A container/image rollback does not downgrade a schema. See [database and recovery](database-and-recovery.md), [deployment](deployment.md), [Server Hand](../hands/server.md).
