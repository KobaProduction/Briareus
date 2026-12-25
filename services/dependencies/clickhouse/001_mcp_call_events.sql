-- Gateway-owned MCP invocation metadata only. No prompts, arguments, responses,
-- authentication data, user identifiers, or provider payloads.
CREATE DATABASE IF NOT EXISTS briareus_history;
CREATE TABLE IF NOT EXISTS briareus_history.mcp_call_events
(
    node_id LowCardinality(String),
    call_id UInt64,
    event_time DateTime64(3, 'UTC'),
    hand LowCardinality(String),
    tool LowCardinality(String),
    trace_id String DEFAULT '',
    span_id String DEFAULT '',
    outcome LowCardinality(String),
    http_status UInt16,
    duration_ms Float64,
    phase LowCardinality(String),
    version UInt8
)
ENGINE = ReplacingMergeTree(version)
PARTITION BY toYYYYMM(event_time)
ORDER BY (node_id, call_id)
SETTINGS index_granularity = 8192;
