# Shared Rust V1 service discovery

`briareus-service-discovery-rs` accepts generic provider `ServiceIdentity`
(id, name, group); there are no SigNoz-specific keys or names. It implements
the private Valkey inventory and 20-second renewable instance leases plus a
bounded, read-only RESP `SCAN`/`GET` reader for Gateway. It never holds user
authority, credentials for upstream providers or application data.

Gateway must separately probe each active service's private
`/health/discovery` endpoint and confirm identity and environment. Discovery
failure must not yield authorization or retain stale available endpoints.
The library is an explicit consumer dependency, not a deployed container.

## Transport resilience

Registration reuses one authenticated connection and pipelines the inventory
update and 20-second lease renewal. Renewals run every five seconds after
startup. A failed or cancelled exchange discards the connection; the next
renewal reconnects. Shutdown removes only the owned lease. Registry connection
and socket deadlines default to one second each. The existing
`VALKEY_REGISTRY_CONNECT_TIMEOUT_SECONDS`, `VALKEY_REGISTRY_SOCKET_TIMEOUT_SECONDS`,
`VALKEY_REGISTRY_FAILURE_GRACE_SECONDS` and `VALKEY_REGISTRY_WARNING_INTERVAL_SECONDS`
settings are validated at registration startup (defaults 1, 1, 15 and 300 seconds).
Sustained failures produce bounded stderr diagnostics and recovery is reported
once per episode.

Discovery readers use a two-second total deadline for each membership or
inventory operation, with bounded RESP parsing. Inventory reads reuse the SCAN
connection and pipeline GET requests in batches of at most 32. Incomplete
responses fail closed; an expired or unavailable lease is never authorization.
