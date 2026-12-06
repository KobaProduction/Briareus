# Briareus http transport

This leaf retains the Python `briareus_http_transport` module for development and
compatibility validation. It is not a deployed Python service. Follow
[shared dependency and Watch Path ownership](../../docs/operations/build-and-watch-paths.md);
this library has no independent deployment watch.

## HTTP client telemetry

The pooled transport records one client span for the logical exchange, including
the final HTTP status and existing retry/pool attributes. HTTP 4xx/5xx responses
set span status ERROR and a numeric status string in `error.type`; successful
1xx/2xx/3xx responses leave status unset. No response body, request headers,
or URL is added by this classification. The response and retry behavior are
unchanged. A provider adapter may handle a 404 and complete its parent MCP
operation successfully; HTTP error counts must not be interpreted as counts
of failed tools. See the [OpenTelemetry HTTP span status convention](https://opentelemetry.io/docs/specs/semconv/http/http-spans/#status).
