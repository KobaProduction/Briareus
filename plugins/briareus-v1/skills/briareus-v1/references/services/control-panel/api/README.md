# Briareus V1 Control Panel API

Native Rust API for account administration, encrypted provider credentials,
runtime policies, invocation audit, cached snapshots and panel HTTP/realtime
contracts. It owns PostgreSQL/SQLite persistence through SQLx and the versioned
[native schema](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/migrations/README.md). No Python runtime is needed.

Gateway is the sole OIDC authority. API has no OIDC configuration, verifier,
provider token exchange or provisioning credential. It uses the authenticated
private Gateway identity contract and checks node, role and expiry before
protected operations. GitHub App authentication for selected integrations
remains a separate provider-specific responsibility.

External clients can supply an access bearer; Gateway converts browser session
context into a private ticket. API WebSockets receive a verified bearer/ticket
from Gateway and preserve the `briareus.v1` protocol. Machine-only internal
routes use `BRIAREUS_SERVICE_TOKEN`. Start Gateway before API.
See [OIDC](../../../docs/oidc.md).

Deploy this owner with its service-owned generic or generated Coolify Compose
on the common node network. Preserve the existing PostgreSQL data and
encryption key. Review the baseline adoption and rollback procedure before
switching the existing service. See [validation](https://github.com/KobaProduction/Briareus/blob/v1/services/control-panel/api/tests/README.md).

Realtime fanout is bounded. If a WebSocket receiver falls behind its event
queue, close it with 1013 rather than silently dropping events. A fresh
authorized subscription obtains an authoritative persisted MCP Calls snapshot.
Call deletion and journal clearing publish events on both the established
management topic and the MCP Calls topic.

Frontend telemetry accepts at most 100 events per batch and a 128 KiB HTTP
body. The API independently projects accepted events onto known categories
and bounded fields before queueing them. Acknowledgements report acceptance
and forwarding configuration, not successful delivery to the collector.

Valkey realtime commands and policy-cache operations reuse a bounded
multiplexed connection with a one-second total command deadline and at most
64 admitted exchanges. The dedicated Pub/Sub connection detects silent loss
with a ten-second heartbeat and two-second response deadline. Reconnects do
not replay publications with ambiguous outcomes. Local event delivery and
PostgreSQL/SQLite persistence remain independent of Valkey availability.
Transport outage/recovery diagnostics use bounded OTLP attributes and stderr;
sustained failures warn after 15 seconds, with reminders no more often than
every 300 seconds.
