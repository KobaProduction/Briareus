# Hand Server resource editor: target boundary

The editor target is `hand-server`, on the node pinned by the authenticated
Control Panel. It is not a user-selected Coolify resource ID, Docker container
name, shell command, or entry in the Dependencies application.

The published Server recipe declares the CPU quota, memory and PID cap through
`SERVER_CPU_LIMIT`, `SERVER_MEMORY_LIMIT` and `SERVER_PIDS_LIMIT`. It does
not declare `shm_size`. The repository defaults (0 CPU quota, 3 GiB memory
and -1 PIDs) are **not observed settings**. Empty input must not reset a
deployment to these defaults. In particular its published 3 GiB fallback is
not the effective Tambov limit.

The existing authenticated `server.terminal_status` read can supply three
cgroup-v2 **observations** from `resources`, not a deployment config:
`cpu_cores`, `memory_bytes`, `pids_limit`. A missing/unreadable limit and a
kernel `max` value both become null; a null must not be presented as a
verified unlimited limit. SHM is unknown unless separately measured from the
target's actual mount. No workspace paths, job listings, SSH keys, tokens
or raw terminal response belong in this editor.

The current Coolify Hand can restart/deploy; it does not expose a typed resource
limit mutation. Saving desired CPU/RAM/PIDs/SHM must not call terminal_exec,
write Compose, relaunch a running Server, change Auto Deploy, or report a live
application. Do not mount Docker or write cgroups from the Panel.

Live adjustment, if a specifically authorized target adapter is introduced
later, needs an effective-value readback, not a successful save/accepted job.
SHM resizing needs a container recreation and independent acceptance, including
an idle job window, preserved workspace/cache/state mounts and post-health.
Never change swap, networking, unrelated environment, or the timeout of
already-running jobs as a side effect of a numeric edit.
