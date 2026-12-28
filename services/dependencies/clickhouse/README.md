# Briareus history: MCP calls (first scope)

Gateway writes one versioned row per MCP tool call. The same row carries
`request_json`, `response_json` and `metadata_json` with ZSTD level 6.
Metadata includes the available account and session aliases, call time,
duration, status and sampled Gateway trace identifiers. The columns
`trace_id` and `span_id` mirror the sampled identifiers when present.
Typed fields support the existing aggregate. Use `FINAL` to collapse
versions by node and call ID. The admission time also protects lookups when
an offset is reused. The idempotent ALTER statements add empty columns to
existing volumes. Old payloads cannot be reconstructed. Update Dependencies
before Gateway. The metrics login has no payload access.

Calls can contain sensitive text, files and command output even after
credential masking. Restrict node membership, network access and backups.
See [Gateway capture and limits](../../gateway/README.md#clickhouse-mcp-calls-projection).

## Resource and data limits

Use one instance on the private node network. The generic Compose owner
builds a small layer over a digest-pinned upstream image. The SQL and XML
ship in that layer so that a missing repository file cannot become an
empty directory during a Coolify parse. The build context excludes other
files and credentials. Regenerate the Coolify entrypoint from the generic
owner whenever the Compose contract changes.

- Docker allows 2 CPUs and 1024 MiB of RAM without swap. The server budget is
  768 MiB with a 32 MiB mark cache. Each query gets two execution threads
  and up to 192 MiB and 30 seconds. Up to four queries can run concurrently.
  Two background merge workers can consolidate small writes.
- Gateway keeps the durable audit and retries failed inserts. The writer
  waits for ClickHouse to flush asynchronous inserts before acknowledging
  a batch. It can insert events, read the aggregate view and select the three
  JSON columns with their lookup keys. It cannot perform DDL. SQL bootstrap runs as a loopback-only
  account with a new password on each start. The expanded user config
  contains hashes. Keep the container and data volume private.
- Daily UTC partitions use a 30-day TTL. The aggregate view filters expired
  events immediately. The physical parts disappear asynchronously after
  every row in the part expires. The call ID and timestamp use Delta and
  ZSTD(6). Other columns use ZSTD(6). Low-cardinality columns store
  repeated labels efficiently.
- ClickHouse leaves a 4 GiB free-space reserve for other workloads on
  the default disk. This applies to ClickHouse allocations and cannot
  constrain other processes on that filesystem. Monitor actual free
  space and Gateway journal growth separately. Alert before the reserve.
- Persistent system log tables are disabled. The console emits warnings
  and errors with Docker rotation at three files of 5 MiB. Avoid streaming
  request bodies or raw traces into the metrics store.

## Read metrics

Inside the running ClickHouse container, run the packaged terminal chart.

```sh
clickhouse-client --user briareus_metrics --queries-file /opt/briareus/metrics.sql
```

For interactive filtering, run `clickhouse-client --user briareus_metrics`
there and select a Hand or tool from the five-minute view.

```sql
SELECT bucket, tool, calls, errors, avg_ms, p95_ms
FROM briareus_history.mcp_metrics_5m
WHERE hand = 'ghidra' AND bucket >= now() - INTERVAL 1 DAY
ORDER BY bucket DESC, tool LIMIT 100;
```

The loopback-only reader uses the runtime credential under a read-only
profile. The view counts terminal calls after replay deduplication.
The daily ranking uses the worst five-minute p95 for each tool.
A successful MCP request does not establish that a native job finished.
Calls without a recognized tool name do not enter this projection.
The Control Panel reads the authenticated Gateway API.

## Rollout and recovery

1. Confirm the node, published revision, automatic deployment triggers,
   current volume identities, backup and restore plan, free space and
   the private DNS name. Coordinate the shared resource maintenance window.
   Configure a different protected Environment Shared Variable on each node.
   Both resources must reference `{{environment.CLICKHOUSE_PASSWORD}}`
   at runtime only. Leave production credentials out of previews.
2. Check the generated entrypoint, image build context, resource limits
   and effective mounts in Coolify. Start Dependencies before enabling
   projection on Gateway. Verify PostgreSQL, Valkey and Hand registration
   after the deployment. No other owner should mount the ClickHouse volume.
3. The upstream entrypoint runs idempotent database/table creation and
   recreates the metrics view on startup. The health query resolves the
   view using the actual writer. Before reusing an older database, inspect
   the engine, partition key, codecs and TTL. CREATE IF NOT EXISTS will
   leave an incompatible historical table unchanged. Stop and migrate it
   separately after a tested backup.
4. Verify one known public MCP tool call, its aggregate and a checkpoint
   advance. Exercise retry and restart in an isolated environment, then
   compare counts with the eligible Gateway calls. Monitor storage, memory,
   failed inserts and lag. A deploy status alone cannot prove delivery.
5. For rollback, disable projection by clearing only the Gateway resource
   reference and restarting that owner through Coolify, or use the prior
   Gateway revision. Preserve both the journal and the database volume.
   Restore the checkpoint consistently with the database or coordinate a
   controlled replay. Never erase production history to retry bootstrap.
