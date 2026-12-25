# Briareus V1 Dependencies

Stable PostgreSQL, Valkey, private ClickHouse and persistent Chromium lifecycle. ZITADEL and the existing Ghidra MCP deployment are external. Dependencies does not build or start Ghidra workers or an MCP bridge.

Deploy this owner with `docker-compose.yaml` or the generated
`docker-compose.coolify.yaml`. Use the common environment Destination/network.
The [Chromium image](https://github.com/KobaProduction/Briareus/blob/v1/services/dependencies/chromium/README.md) still executes Debian's Python-based
Supervisor as its process manager. This is separate from the completed
Briareus-owned Python *source* removal and must be replaced before reporting
Python-free infrastructure runtime acceptance. Never remove Supervisor from a
running browser container without its authenticated lifecycle replacement.

## Valkey lifecycle (RAM-only)

Valkey is a reconstructible cache/discovery service, not a durable database.
Automatic AOF and RDB persistence are disabled (`--appendonly no --save ""`).
The runtime directory `/run/valkey` is a private-container tmpfs (16 MiB
scratch ceiling, not a limit on Valkey's in-memory keyspace). The existing
`valkey-data` volume is retained at `/data` read-only for rollback, separate
from the runtime directory, so an old dump cannot be loaded by this mode.
Do not delete or rename that volume as part of this deployment.

After a cold restart, each running Hand renews inventory and its 20-second
lease every five seconds; Gateway requires a fresh lease and readiness
probe. API database-backed terminal policy is refilled on demand; realtime
Pub/Sub reconnects and local delivery remains independent of Valkey.
Messages missed during a disconnect are not replayed. A short MCP routing
outage is expected during registry recovery. PostgreSQL and Chromium
storage/configuration are unchanged.

Deploy only the Dependencies owner through its existing release policy.
Coolify may recreate all three containers in that Compose resource; verify
database/browser storage identities and consumers before/after rollout.
Accept RAM-only using effective CONFIG GET (appendonly, save, dir),
a fresh Valkey uptime, renewed leases and private readiness for all installed
Hands, and actual API/MCP calls. The old volume is not the authoritative
account store; do not restore obsolete cache state unless explicitly rolling
back. Roll back the owner configuration without deleting existing volumes.

Chromium has a configurable `/dev/shm` tmpfs capacity (`CHROMIUM_SHM_SIZE`,
4 GiB by default). It is a ceiling, not preallocated RAM; memory used here
counts toward the Chromium cgroup budget. The installed Debian Chromium
launcher falls back to temporary files when available shared memory is below
its threshold (approximately 3.8 GiB in the current package). Keep sufficient
capacity on the node, and verify the effective mount size and launch flags
after recreating the Chromium container. Persistent profile and download
volumes remain unchanged.

## ClickHouse MCP invocation history

The private `clickhouse` service uses a dedicated persistent volume and
initializes only `briareus_history.mcp_call_events`. It has no published host
port. Configure `CLICKHOUSE_USERNAME` and `CLICKHOUSE_PASSWORD` in the
Dependencies resource; configure `CLICKHOUSE_URL=http://clickhouse:8123`
and the matching credentials in the Gateway resource. Without that URL the
Gateway continues its existing durable audit without analytical replication.
Do not publish either service with placeholder credentials. The ClickHouse
volume requires a disk budget and backup/recovery acceptance before production
activation; it is **not** a substitute for the Gateway audit journal.
