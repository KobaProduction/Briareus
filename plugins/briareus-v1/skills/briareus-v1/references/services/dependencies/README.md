# Briareus V1 Dependencies

Stable PostgreSQL, Valkey and private ClickHouse lifecycle. ZITADEL and the existing Ghidra MCP deployment are external. Dependencies does not build or start Ghidra workers or an MCP bridge.

Deploy this owner with `docker-compose.yaml` or the generated
`docker-compose.coolify.yaml`. Use the common environment Destination/network.
Chromium is operated by the independent `Provider / Chromium` deployment,
not this resource. The old browser and workspace volumes are not mounted here;
removing their Compose declarations does not delete existing physical volumes.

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
outage is expected during registry recovery. PostgreSQL storage/configuration is unchanged.

Deploy only the Dependencies owner through its existing release policy.
Coolify may recreate the existing PostgreSQL/Valkey containers in that Compose resource; verify
database/browser storage identities and consumers before/after rollout.
Accept RAM-only using effective CONFIG GET (appendonly, save, dir),
a fresh Valkey uptime, renewed leases and private readiness for all installed
Hands, and actual API/MCP calls. The old volume is not the authoritative
account store; do not restore obsolete cache state unless explicitly rolling
back. Roll back the owner configuration without deleting existing volumes.

## ClickHouse MCP invocation history

The private `clickhouse` service uses a dedicated persistent volume and
initializes only `briareus_history.mcp_call_events`. It has no published host
port. The service uses the fixed private username `briareus_mcp` and DNS
`clickhouse:8123`. Only `CLICKHOUSE_PASSWORD` is required as an Environment
Shared Variable, referenced by both Dependencies and Gateway. Gateway derives
its private URL and username from the deployment contract automatically. When
the password is not configured in Gateway, analytical replication is disabled
and the existing durable audit remains operational.
Do not publish either service with placeholder credentials. The ClickHouse
volume requires a disk budget and backup/recovery acceptance before production
activation; it is **not** a substitute for the Gateway audit journal.

ClickHouse runs as a single private instance. Coolify builds the pinned
upstream image with the schema and profiles from the `clickhouse/` context.
Keep the full `services/dependencies/**` watch path. No repository bind,
host port, additional network or Keeper is needed. PostgreSQL and Valkey
retain their existing mounts. Inspect the resolved volume names before
authorizing a rollout of this shared resource.

Start with two CPUs and 1024 MiB of RAM. Retain MCP requests, responses and metadata for
30 days. Restrict access to the private volume and backups. The local read-only report shows volume, failures and latency.
Run this inside the ClickHouse container without supplying a password
on the command line.

```sh
clickhouse-client --user briareus_metrics --queries-file /opt/briareus/metrics.sql
```

See the ClickHouse runbook in `services/dependencies/clickhouse/README.md`
for activation, disk protection, acceptance and recovery.
