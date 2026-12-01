# Briareus http transport

This leaf owns the `briareus_http_transport` module.

Consumers: control-panel-api, gateway, github, gitlab, web, server, analysis, ghidra, observability.

Its deployment watch is `shared/http_transport/**`. Category directories are not
source packages or broad deployment watches. Service configuration fields live
with their service/capability; dependencies contain no imports from this module.

## HTTP client telemetry

The pooled transport records one client span for the logical exchange, including
the final HTTP status and existing retry/pool attributes. HTTP 4xx/5xx responses
set span status ERROR and a numeric status string in `error.type`; successful
1xx/2xx/3xx responses leave status unset. No response body, request headers,
or URL is added by this classification. The response and retry behavior are
unchanged. A provider adapter may handle a 404 and complete its parent MCP
operation successfully; HTTP error counts must not be interpreted as counts
of failed tools. See the [OpenTelemetry HTTP span status convention](https://opentelemetry.io/docs/specs/semconv/http/http-spans/#status).
