# Shared Rust V1 service discovery

`briareus-service-discovery-rs` accepts generic provider `ServiceIdentity`
(id, name, group). Each registration validates these fields, including reserved route prefixes. It implements
the private Valkey inventory and 20-second renewable instance leases plus a
bounded, read-only RESP `SCAN`/`GETRANGE` reader for Gateway. It never holds user
authority, credentials for upstream providers or application data.

Gateway must separately probe each active service's private
`/health/discovery` endpoint and confirm identity and environment. Discovery
failure must not yield authorization or retain stale available endpoints.
The library is an explicit consumer dependency, not a deployed container.

## Transport resilience

Registration reuses one authenticated connection and pipelines the inventory
update and 20-second lease renewal. Renewals run every five seconds after
startup. Each replica refreshes the same inventory record with a 60-second
TTL. Shutdown deletes only its own lease. Failed or cancelled exchanges
discard the connection and the next renewal reconnects. Registry connection
and socket deadlines default to one second each. The existing
`VALKEY_REGISTRY_CONNECT_TIMEOUT_SECONDS`, `VALKEY_REGISTRY_SOCKET_TIMEOUT_SECONDS`,
`VALKEY_REGISTRY_FAILURE_GRACE_SECONDS` and `VALKEY_REGISTRY_WARNING_INTERVAL_SECONDS`
settings are validated at registration startup (defaults 1, 1, 15 and 300 seconds).
Sustained failures produce bounded stderr diagnostics and recovery is reported
once per episode.

Each live snapshot has a two-second overall deadline. The reader scans lease
keys, deduplicates service IDs and looks up only their inventory records.
Historical records without leases cannot fill the membership limit. The reader
reuses the scan connection and pipelines up to 32 `GETRANGE` requests. Each
reply is bounded to 8193 bytes to detect records exceeding the 8192-byte limit.
Malformed JSON, invalid UTF-8, wrong key types and oversized records are ignored
individually. Authorization errors, malformed protocol frames, timeouts and
other transport failures invalidate the snapshot.
