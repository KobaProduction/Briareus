# Shared Rust Hand foundation

This directory is a **reusable library**, not a new MCP service or a persistence owner.

The crate `briareus-hand-core` provides Rust contracts for:

- `AccountDirectory`: asynchronous provider-scoped account listing and single-account resolution; clients depend on this interface rather than a Control Panel database.
- `ResolvedAccount`: typed provider account with a **safe public projection**. Credential fields never enter ordinary MCP responses.
- `JsonHttp`: bounded HTTP/JSON requests with configurable TLS validation, CA trust, request deadlines, an 8 MiB response ceiling and **redirects disabled** (preventing API keys from following untrusted 3xx locations). `ProviderRequestHeaders` groups the selected authentication header with fixed provider defaults without placing credentials in the reusable connection pool's headers.
- `HandError`: stable caller-facing error categories that do not interpolate upstream bodies or API credentials.
- `Gateway-owned invocation audit`: public MCP ingress/egress is recorded by Gateway
  in its own bounded durable journal; no Hand reporter, Control Panel callback
  or shared HandCore audit-publishing library remains. Native provider/worker
  evidence stays with each Hand and is separate from the public audit.
- `Telemetry` and `TelemetryConfig`: Hand instruments using the shared
  `shared/telemetry` OpenTelemetry SDK runtime
  for three OTLP/HTTP signals. All exporter workers and queues are absent when
  `OTEL_ENDPOINT` is empty; with a collector configured, trace/log queues
  are limited to 64/32 entries and exported batches to 16. Collector auth
  never follows redirects. No provider payloads or secrets enter telemetry.
- `DiscoveryRegistry`: opt-in minimal authenticated Valkey RESP registry
  with Python-compatible inventory and expiring service leases, without
  maintaining a second user authority or caching grants.
- `ProviderHttpCache`: reusable bounded LRU of per-account, per-provider HTTP
  connection pools. Each caller must **first** re-resolve the Hand-owned
  account; revision, credential, endpoint and TLS changes invalidate the pool.
  Zero-capacity mode disables reuse; no authorizations or encrypted account
  databases are persisted by this component.

Native Hands reuse the shared account contract while owning their provider credentials and policies in their own schema. They must **not** recreate a second account authority, token issuer, global session state or mandatory Panel callback. Reuse is limited to actual consumers; no parallel implementation is automatically routed by Gateway.

**Acceptance boundary:** Gateway-owned durable invocation-audit admission, pre-dispatch
rejection coverage, real OpenTelemetry collector delivery and propagated
parent context, authenticated OIDC/Gateway admission, discovery/leases,
and Control Panel account/Valkey behavior require owner-specific evidence.
The provider HTTP pool reacts to account revisions, but is not a shared
account-authority cache. Do not infer current live acceptance from library
tests; follow [validation levels](../../../docs/operations/testing.md).

See the [SigNoz Hand](../../../services/hands/observability/signoz/README.md) and source-control Hands for consumers. The reusable crate has no independently deployed container.

## Source-control consumers

`JsonHttp::json_response` returns the exact successful HTTP status alongside
bounded JSON. Its typed API segments distinguish ordinary route components
from opaque namespace/project selectors; the latter are percent-encoded as
one component without changing the configured origin or API prefix. Static
provider headers reuse the same client builder and TLS policy. Automatic
transport retries are disabled, including protocol-level retries; callers
must explicitly decide whether an operation can safely be retried.
Existing JSON and 204 interfaces retain their response contracts.
Repository provisioning callers may opt into a fixed operation phase and
permission hint on a request-local client clone. Errors retain their underlying
classification for audit/telemetry and uncertain-mutation handling, with
allowlisted request IDs, numeric HTTP status/rate observations and known
fixed upstream message categories. Arbitrary provider bodies, request URLs
and authorization material are never included. Provider spans identify the
provisioning phase and observed safe request ID when available; ordinary
REST consumers retain their original error contracts.

JSON responses also expose the pagination headers used by GitLab. Anonymous
clients omit credentials and reject non-read requests. Raw file reads use
the same authenticated route builder and bounded body reader; a provider
redirect is fetched by a fresh credential-free HTTPS client, with no proxy,
TLS hostname verification, DNS resolution pinned to a checked public address,
and a bounded redirect count. The conservative public-unicast check rejects
special-use addresses. Local fixtures verify rejection of private redirects;
live external redirected-download acceptance remains separate.


## Streaming provider consumers

`JsonHttp::post_sse` supports authenticated, bounded event-stream POST requests
on fixed provider paths. It preserves the same credential, TLS and redirect
boundaries, accepts a caller deadline of up to 300 seconds, and stops on a
visitor-confirmed terminal event. An ended or truncated stream without a
terminal event is an error. Cancellation closes local reading; it does not
prove the remote operation has been canceled. The transport does not retry
submissions. `json_trailing` supports fixed provider routes requiring a final
slash without changing ordinary JSON route semantics. Grafana is the first
consumer.

## Error semantics

`ToolOutcome` groups the caller's catalog-validated scope/tool label, start time and
safe `HandError` result. Updated native facades use `record_outcome_with_policy`
and a typed `DiagnosticPolicy`: `All` emits warnings/errors, `FailuresOnly`
omits expected caller-rejection warnings, `RejectionsOnly` emits just those
warnings, and `AlreadyReported` suppresses a duplicate native-backend log.
The original positional-flag `record_outcome_with_diagnostics` and safe-details
methods remain as compatibility adapters for published V1 Hand revisions until
their owners migrate independently. All policies preserve metrics, tool spans
and error status; none changes MCP results, Gateway audit, retry or authorization.

Caller rejections and runtime failures are independent of MCP success/error
and HTTP status. Explicit invalid arguments or known provider rejections
retain a failed invocation and a rejection counter, but produce WARNING
rather than ERROR. Classify a known response at the selected provider
operation, not from an arbitrary HTTP code or user-visible error string.
The original safe HTTP category remains in diagnostic attributes and the
caller reply. Internal service-token failures, malformed responses,
unclassified HTTP 400/403, redirects, rate limits, 5xx, filesystem and
unknown execution failures remain errors. No request is retried or authorized
by its telemetry classification.

Native analysis proxies accept bounded private outcome/diagnostic-owner
metadata from their configured backend. They retain their own metrics,
trace status and native diagnostics, suppressing a duplicate diagnostic only when the
backend explicitly owns the diagnostic. A missing/unknown classification
fails loud; private metadata is removed from the public response.
